# Arquitetura — esp32-logcat

> **O quê / por quê** → `prd/v1.md` · **No fio** → `spec/wire-format.md` · **Quando** → `ROADMAP.md` · **Como escrever** → `CONVENTIONS.md`
> Este documento descreve **como** o sistema funciona por dentro.

## 1. Visão geral

```
                         ┌──────────────────── ESP32-C3 ─────────────────────┐
  código da aplicação    │                                                   │
  ESP_LOGI(TAG, ...)  ───┼─► [IdfLogHook] ──vsnprintf──► LogRecord           │
  logs do próprio IDF ───┤      (contexto de quem loga)      │               │
                         │                                   ▼ xQueueSend(0) │
                         │                         ┌──── LogQueue ────┐      │
                         │                         └────────┬─────────┘      │
                         │                                  ▼                │
                         │                          [WriterTask] prio baixa  │
                         │              ┌───────────┬───────┴──────┬─────────┤
                         │              ▼           ▼              ▼         │
                         │        UsbJtagSink   RingBuffer   RotatingStore   │
                         │        (console)      (RAM)      (LittleFS/flash) │
                         │              │        LastWords (RTC_NOINIT)      │
                         │        [Console] ◄── comandos: info, log dump ... │
                         └──────────────┼────────────────────────────────────┘
                                        │ USB (texto)
                         ┌──────────────▼──────── PC ────────────────────────┐
                         │ esp-logcat: Transport → Parser → Filter → Render  │
                         │             (serial | arquivo)        (terminal,  │
                         │                                       arquivo)    │
                         └───────────────────────────────────────────────────┘
```

Princípio central: **quem loga paga o mínimo e nunca espera.** Todo I/O lento
(USB, flash) acontece na `WriterTask`.

## 2. Camadas (ports & adapters)

```
firmware/
  components/esp32_logcat/include/  API PÚBLICA — esp32_logcat.h, em C (o único header público)
  components/esp32_logcat/core/     NÚCLEO — C++17 puro, zero dependência de plataforma
  components/esp32_logcat/port/     ADAPTADORES — implementam as interfaces com IDF/FreeRTOS/LittleFS,
                                    e a API (port/esp32_logcat.cpp monta tudo, estático)
  examples/demo/main/               APP DE DEMO — gera logs, crash de teste, tarefa crítica de 1 kHz
  examples/c_minimal/               EXEMPLO EM C — o menor uso da API
```

**A fronteira em C (#94).** Quem usa o componente vê só `esp32_logcat.h`: `init`, `set_level`,
`sync`, `set_uart_mirror`, `get_info`. Nenhum tipo C++ atravessa a fronteira. O `init` faz a
ordem de partida que antes ficava no `app_main` da demo: NVS e contador de boot, saídas, flash,
tarefa escritora, hook, linhas de boot, console. O filtro de tags passa a ter dois escritores (o
console e o `set_level`), que entram em série por um mutex estático; as leituras, em toda
chamada de log, continuam sem lock (ADR-004).

O núcleo compila e é testado no PC (`firmware/test/host`, presets do CMake). Os adaptadores só existem no alvo.
Regra: **dependência aponta para dentro** — adaptador conhece o núcleo, núcleo não
conhece adaptador.

### 2.1 Núcleo (`components/esp32_logcat/core`)

| Módulo | Responsabilidade |
|--------|------------------|
| `LogRecord` | Struct de tamanho fixo: `boot`, `seq`, `uptime_ms`, `level`, `tag[16]`, `msg[N]`, `truncated` |
| `LineFormatter` | `LogRecord` → linha de texto no formato da spec (wire-format §1) |
| `LineParser` | Linha → `LogRecord` (usado no firmware para ler a flash e espelhado no host) |
| `RingBuffer<T, N>` | Buffer circular estático, sobrescreve o mais antigo. Sem construtor (pode viver em `RTC_NOINIT`), `is_consistent()` para validar memória que sobreviveu a reset; **não** é thread-safe |
| `TagLevelFilter` | Nível por tag + nível padrão, tabela estática de 16 tags; `None` silencia. Um escritor (console), leitores sem lock em todo log; só load/store atômicos |
| `RotatingStore` | Lógica de rotação: arquivo corrente, limite por arquivo e total, descarte do mais antigo — sobre a interface `FileSystem` |
| `CommandParser` | Linha de pedido do console (`<id> <comando> [args]`) → `Command` (tipo, id a ecoar, tag e nível). Entende o pedido inteiro ou o rejeita (`bad_command`/`bad_args`); função pura |
| `ReplyFormatter` | Monta as linhas de resposta (`#>`, `#.`, `#!`, `#BEGIN`, `#END`) num buffer fixo e recusa montar uma linha malformada; CRC-32 do bloco de dump (tabela de 16 entradas) |
| `Console` | Bytes recebidos → linhas → comandos executados → respostas; só a parte de plataforma fica no adaptador (`ConsolePlatform`) |
| `ReplyServer` | O lado da `WriterTask` no console: escreve as respostas e serve um bloco, uma linha por volta |
| `RamTail` | `Sink` com as últimas 32 linhas em RAM (`log tail`); congela enquanto um bloco sai |
| `GatedSink` | Tira a USB do log enquanto um bloco está aberto |
| `Sequencer` | Contador `seq` por boot e contador de linhas descartadas |

### 2.2 Interfaces (ports) definidas no núcleo

```cpp
struct Clock      { virtual uint32_t uptime_ms() = 0; };
struct Sink       { virtual void write(const char* line, size_t len) = 0;
                    virtual void flush() = 0; };
class FileSystem {  // logcat/file_system.hpp (#22)
    virtual bool   open_append(const char* name) = 0;   // um aberto por vez, para acrescentar
    virtual size_t write(const char* data, size_t len) = 0;  // pode ser curta (partição cheia)
    virtual bool   sync() = 0;                           // só o que passou por sync é durável
    virtual void   close() = 0;
    virtual int32_t size(const char* name) = 0;          // como no último sync; -1 se não existe
    virtual size_t read(const char* name, uint32_t offset, char* out, size_t len) = 0;
    virtual bool   remove(const char* name) = 0;
    virtual bool   rename(const char* from, const char* to) = 0;
    virtual size_t list(NameVisitor& visitor) = 0;       // sem heap: um visitante por arquivo
};
struct BootInfo   { virtual uint32_t boot_count() = 0;
                    virtual ResetReason reset_reason() = 0; };
```

### 2.3 Adaptadores (`components/esp32_logcat/port`)

| Adaptador | Implementa | Base |
|-----------|-----------|------|
| `IdfLogHook` | entrada de logs | `esp_log_set_vprintf` |
| `FreeRtosLogQueue` | fila não bloqueante | `xQueueSend(..., 0)` |
| `UsbJtagSink` | `Sink` | `usb_serial_jtag` driver |
| `UartSink` | `Sink` | `uart` driver (porta da ponte USB-UART) |
| `LittleFsFileSystem` | `FileSystem` | `esp_littlefs` na partição `logs`, por descritores POSIX (#24) |
| `FlashStore` | — | monta a partição, liga o `RotatingStore` como sink, sync a cada 5 s pela `WriterTask`, publica os números para o `stats` |
| `NvsBootStore` | `BootStore` | o contador de boots na NVS (namespace `logcat`, chave `boot`); `next_boot()` no núcleo soma 1, vai de 1 a 9999 (o que a linha mostra) e reserva o 0 para "desconhecido" (#25). O motivo vem de `esp_reset_reason()` (`reset_reason.hpp`) |
| `RtcLastWords` | último suspiro | buffer em `RTC_NOINIT_ATTR` |
| `EspClock` | `Clock` | `esp_timer_get_time()` |

## 3. Caminho de um log (detalhes que importam)

1. **Captura.** `IdfLogHook` recebe `(fmt, va_list)`. O `va_list` **não pode atravessar
   tarefas**, então a formatação da *mensagem* (`vsnprintf`) acontece no contexto de
   quem logou, num buffer local de tamanho fixo. É o único custo pago pelo chamador —
   documentado e medido no M2.
2. **Enfileiramento.** `LogRecord` montado e enviado com timeout **zero**.
   Fila cheia → descarta e incrementa `dropped`. Na próxima linha que passar, a
   `WriterTask` emite `W LOGCAT: dropped N lines`. Nunca bloquear.
3. **Escrita.** `WriterTask` (prioridade baixa) consome a fila e envia a cada sink.
4. **Flush para flash.** Periódico (5 s) **ou** imediato se nível ≥ ERROR **ou** por comando.
5. **Último suspiro.** Toda linha também vai para um mini ring em `RTC_NOINIT`
   (sobrevive a panic/WDT/reset por software, **não** a falta de energia).
   Protegido por número mágico + CRC; validado no boot e despejado no log como
   `I LASTWORDS: ...`.

### Armadilhas tratadas

| Problema | Solução |
|----------|---------|
| Recursão: LittleFS ou driver USB logam dentro da `WriterTask` | O hook reconhece a própria `WriterTask` e manda o texto cru para o console (UART), sem fila: o sink USB pode ser justamente quem está falhando, e a fila formaria o laço escrever → logar → enfileirar → escrever |
| Host ausente na USB nativa | `UsbJtagSink` escreve com timeout 0 no ring buffer do driver (linha inteira ou nada); linhas recusadas são contadas e reportadas (`W LOGCAT: N lines not sent to usb`) quando o host volta |
| Log em ISR | `ESP_LOGx` é proibido em ISR; usar `ESP_DRAM_LOGx` (não passa pelo hook) ou sinalizar uma tarefa |
| Logs antes do hook | Logs do bootloader e do início do app saem pelo console padrão; o hook é instalado o mais cedo possível em `app_main` |
| Mensagem maior que `msg[N]` | Trunca e marca `truncated`; a linha mostra até 124 chars + `...` (ADR-006) |
| `\n` ou bytes não ASCII na mensagem | O formatter troca por `?`: uma mensagem nunca vira duas linhas (ADR-006) |
| Desgaste da flash | Escrita em lote no flush; LittleFS faz *wear leveling* |
| Corte de energia no meio da escrita | LittleFS é resiliente a falha de energia; perde-se no máximo a janela de flush |

## 4. Boot

```
app_main()
 ├─ NvsBootInfo: boot_count++ , reset_reason
 ├─ instala IdfLogHook + cria fila + WriterTask
 ├─ RtcLastWords: valida → despeja linhas do boot anterior → reinicia buffer
 ├─ LittleFsFileSystem: monta partição "logs" (formata se corrompida)
 ├─ log: I LOGCAT: boot=<n> reason=<PANIC|WDT|POWERON|SW|...> fw=<versão>
 └─ Console + app de demo
```

## 5. Persistência em flash

- Partição `logs` (512 KB, LittleFS).
- Arquivos `log_000.txt` … `log_999.txt`; corrente = maior índice (`RotatingStore`, #23).
- Limite por arquivo: 64 KB. Limite total: 448 KB (folga para os blocos e metadados do
  LittleFS: no modelo de blocos de 4 KB do fake, o orçamento cabe nos 512 KB).
- Antes de cada linha, o store gira o arquivo se ela não cabe e remove os mais antigos até o
  total mais a linha caber: **a partição nunca passa do limite**, nem por um instante. Um
  arquivo antigo que não se deixa apagar faz a linha ser recusada (e contada), nunca o limite
  ser passado.
- Uma linha, um `write()`. Ao abrir o arquivo corrente (no boot ou depois de uma escrita
  curta), se o último byte não é `\n`, o store acrescenta `DEL` + `\n` antes da próxima linha,
  mesmo que essa linha vá para um arquivo novo: o pedaço vira uma linha `torn` e nunca gruda no
  próximo registro, nem num dump que junte os arquivos.
- Um arquivo mais novo com dados que não abre é pulado (próximo índice), uma vez só: um FS
  quebrado não consome os índices apagando o histórico.
- Com blocos de 4 KB do LittleFS (cada um guarda ~4088 bytes do arquivo), 448 KB de log ocupam
  quase todos os 128 blocos da partição: a conta fecha no modelo do fake, e precisa ser
  confirmada na placa (#24). Se a folga for pequena, o limite total cai para 384 KB.
- Depois de `log_999`, os arquivos são renomeados para `log_000…` na mesma ordem (em ordem
  crescente, então um corte no meio deixa os índices ainda em ordem).
- Uma escrita curta perde, no LittleFS, o que o arquivo tinha recebido desde o último `sync`:
  o intervalo de flush (#26) é a janela de perda também para a partição cheia.
- Leitura: `FileLineReader` lê o arquivo em blocos de 512 bytes, separa linhas com um buffer
  de 171 bytes, conta cada `ParseStatus`, e pula o resto de uma linha longa demais.
- Conteúdo: as mesmas linhas de texto do console → o host lê com o mesmo parser.
- Na placa (#24, #26): a `FlushPolicy` do núcleo decide o sync: a cada 5 s com bytes
  pendentes, depois de uma linha ERROR (no máximo 1 sync/s, feito quando a fila esvazia) e por
  pedido (`log sync`, `reboot`). Crash e corte perdem até 5 s, um ERROR até ~1 s.
  Gravar na flash desliga o cache: `CONFIG_SPI_FLASH_AUTO_SUSPEND` mantém a tarefa crítica
  abaixo de 1 ms (`hardware.md`, item 9).

## 6. Protocolo no fio (USB)

Resumo. O contrato exato está em `spec/wire-format.md` (§1 linha de log, §2 respostas,
§3 bloco de dump); em caso de diferença, vale a spec.

Tudo é texto, linha a linha (`\n`), ASCII imprimível, no máximo 170 bytes por linha. O host
manda pedidos `<id> <comando> [args]` (id `1`–`9999`, ou `-` digitado à mão), e o
dispositivo responde ecoando o id (ADR-012):

| Tipo | Formato | Exemplo |
|------|---------|---------|
| Log | `<boot>:<seq> <uptime> <L> <TAG>: <msg>` | `0042:000137 0000123456 W PRESSURE: fora da faixa` |
| Resposta, dados | `#> <id> <chave=valor> ...` | `#> 7 fw=0.3.0 proto=1 uptime_ms=5123` |
| Resposta, fim ok | `#. <id> ok` | `#. 7 ok` |
| Resposta, fim com erro | `#! <id> <código> [texto]` | `#! 3 full tag table full (16 tags)` |
| Bloco de dump | `#BEGIN <id> <nome> <bytes>` … `<bytes>` bytes do arquivo … `#END <id> <crc32>` | `#BEGIN 4 log_003.txt 4096` |

Toda resposta termina com exatamente um `#.` ou `#!`, e um bloco de dump vem antes dele. O
conteúdo do bloco é o do arquivo byte a byte, inclusive lixo de flash e linhas rasgadas: o
host o lê pela contagem de bytes, confere o CRC-32 e passa as linhas pelo parser de log. Com um
bloco aberto, o log não vai para a USB (flash e RTC seguem). As respostas passam por uma fila
própria, que a tarefa escritora atende antes da fila de log (alternando com ela), e nunca
intercalam bytes com o log. Campo desconhecido é omitido, nunca zero. O host separa os
tipos; linha de protocolo malformada, ou que não casa com nenhum tipo, é exibida como "raw"
(ex.: saída do bootloader). Casos compartilhados: `conformance/reply_cases.tsv`.

**`log dump` e `log clear` (#29).** Os dois mexem no store, que só a tarefa escritora usa
(ADR-003, contrato do `FileSystem`), então os dois rodam nela:
- O dump é servido pelo `ReplyServer` através da porta `LogArchive` (núcleo), que o `FlashStore`
  implementa. Ele sincroniza, anota a lista e os tamanhos dos arquivos e manda um pedaço de
  512 B por passo. Entre os passos, a tarefa continua drenando a fila de log para a flash. O
  arquivo é lido por um descritor próprio, ao lado do que acrescenta linhas.
- Se a rotação apagar um arquivo durante o dump, o dump termina com `failed`. A rotação não
  espera, porque segurá-la faria o store recusar linhas com a partição cheia.
- O clear é um pedido do console, como o `log sync`. Uma máquina de estados atômica garante
  que um pedido que esgotou o tempo seja retirado antes de rodar: um clear nunca acontece
  depois de o console responder `failed`. Durante um dump, a resposta é `busy`.

## 7. Ferramenta host (`host/`)

Em Rust desde a v0.5.0 (ADR-014); até a v0.4.0 era um pacote Python com as mesmas camadas
(ADR-008). Um workspace Cargo com três crates, de baixo para cima:

```
logcat-serial (bytes, avisos) → pipeline (Event) → filter → render (Styled) → { stream | tui | shell | dump }
                                  ↑ logcat-wire: linhas, blocos, sessão, continuidade
                                  ↘ console (pedidos e respostas) ↗
```

```
crates/logcat-wire/     o formato do fio, sem I/O, no_std + alloc, sem dependências (ADR-014 §7)
  line.rs               uma linha: o formato estrito do log, e o que não é log (IDF, raw, inválida)
  splitter.rs           bytes → linhas, com o limite de 1024 bytes
  frame.rs              Framer: linhas e blocos #BEGIN…#END lidos pela contagem de bytes (§3)
  reply.rs, request.rs  linhas do console (§2), nos dois sentidos
  crc.rs                CRC-32 dos blocos
  continuity.rs         lacunas e reordenação de seq, reinícios (rst: e timestamp), uptime que volta
  session.rs, encoding.rs  arquivo de sessão (§4) e BOM/UTF-16 dos arquivos lidos
crates/logcat-serial/   portas: descoberta, abertura sem reset (DTR/RTS), reconexão por número de
                        série ou posição no USB; uma thread lê, e as escritas do console entram
                        entre uma leitura e outra
crates/esp-logcat/      a CLI (clap): ports | stream | replay | tui | shell | dump
  pipeline.rs           bytes → Event: separa, classifica, segue o seq, conta; no console, troca
                        o splitter pelo Framer
  source.rs             de onde vêm os bytes: transporte serial ou arquivo
  filter.rs             sintaxe estilo logcat: "*:W" "PRESSURE:D"
  render.rs             Event → Styled: cores por nível, hora do PC, escapes do texto da placa
  stream.rs             stream e replay: as linhas da placa no stdout, avisos e resumo no stderr
  console.rs            ids dos pedidos, respostas casadas por id, timeout, reinício como
                        sucesso de reboot/crash, blocos; JSON da resposta (ADR-012 §6). Sem I/O
                        e sem relógio próprio
  shell.rs              frontend do console: um comando só, prompt (rustyline) ou pipe
  dump.rs               os blocos com CRC certo em arquivos de uma pasta nova
  tui/                  frontend interativo (ratatui): worker com o backend, estado, desenho
```

Camadas (ADR-008, mantidas no ADR-014): `logcat-wire` não sabe de porta nem de arquivo, e é o
que o firmware em Rust do ADR-011 vai poder usar. Só os frontends (`main.rs`, `shell`, `tui/`)
falam com o terminal; o resto é testado sem placa e sem TTY, com os casos compartilhados de
`conformance/`. `stream` e `replay` continuam texto em stdout (pipe, `> arquivo`); o TUI é um
consumidor a mais do mesmo backend. O texto da placa é dado, nunca sequência de controle: o
renderer troca caracteres de controle e de formatação por escapes ASCII (`\x1b`, `‮`).
Entrada da placa nunca causa pânico: `unwrap`, `expect` e índice direto só em testes (clippy).

Dependências: `serialport`, `clap`, `anstream`/`anstyle` (cores), `ratatui`/`crossterm` (TUI),
`rustyline` (prompt do shell), `ctrlc`, `jiff` (hora local). Um binário por SO, sem runtime:
no Windows o runtime de C vai dentro do `.exe`.

## 8. Orçamento de memória (estimativa inicial, validar no M2)

| Item | RAM |
|------|-----|
| Fila: 32 × `LogRecord` (~160 B) | ~5 KB |
| `RamTail`: 32 linhas formatadas | ~5,5 KB |
| Fila de respostas: 4 × ~180 B | ~0,7 KB |
| Stack da `WriterTask` | 4 KB |
| Stack da tarefa do console | 4 KB |
| LastWords (RTC) | 2 KB |
| **Total** | **~21 KB** de ~400 KB do C3 |

## 9. Decisões registradas

Decisões relevantes viram ADRs em `docs/context/decisions/` (modelo em `CONVENTIONS.md`).
Iniciais:

- ADR-001: ESP-IDF via PlatformIO (C++17) em vez de framework Arduino
- ADR-002: Formato de linha em texto legível na v1 (binário fica para a v3)
- ADR-003: Núcleo independente de plataforma (ports & adapters) testado em `native`
- ADR-004: Descartar logs com fila cheia em vez de bloquear
- ADR-005: C++17 estrito só no núcleo, testado no PC
- ADR-006: Linhas de log só com ASCII imprimível
- ADR-007: Sem checksum por linha na v1
- ADR-008: Host em camadas, com TUI (Textual) como segundo frontend

Propostas para depois da v1 (ROADMAP, "Depois da v1"):

- ADR-009: v2 como componente ESP-IDF multichip, só na família Espressif
- ADR-010: Host em Go na v2.x (substituída pelo ADR-014)
- ADR-011: Firmware em Rust na v3, como crate `no_std` paralelo

Aceitas para o M5.5 (antes da v1.0):

- ADR-013: Build do firmware em ESP-IDF puro (`idf.py`), sem PlatformIO
- ADR-014: Host em Rust (substitui o ADR-008 na parte do Textual; feito na v0.5.0)
