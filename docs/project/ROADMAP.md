# Roadmap — esp32-logcat

> Escopo e critérios de aceite → `docs/context/prd/` (v1 corrente) · Formato no fio →
> `docs/context/spec/wire-format.md` · Componentes → `ARCHITECTURE.md` · Placa → `hardware.md`
> 🖥️ = roda sem hardware (PC/`native`) · 🔌 = precisa da placa
> Hardware chegou em 06/nov/2026 (previsão era ~11/nov).

Cada marco termina com: testes passando no CI, commit/tag e este arquivo atualizado.

---

## Fase 1 — antes do hardware (encerrada em 06/nov)

### M0 · Fundação 🖥️ — `v0.1.0`
- [x] Repositório: `README.md` (esqueleto), `LICENSE` (MIT), `.gitignore` (PlatformIO + Python)
- [x] `firmware/platformio.ini` com `env:esp32c3` (framework espidf) e `env:native`
- [x] `firmware/partitions.csv` (PRD §5)
- [x] Firmware "hello" que compila para o C3 (sem gravar)
- [x] `host/pyproject.toml`, `.venv`, pacote `esp_logcat` com CLI vazia
- [x] `.clang-format`, `ruff` configurados
- [x] CI (`.github/workflows/ci.yml`): `pio test -e native`, `pio run -e esp32c3`, `pytest`, `ruff`
- [x] ADRs 001–005
- **Pronto quando:** CI verde num push.

### M1 · Núcleo 🖥️ — `v0.2.0`
- [x] `LogRecord`, `Sequencer`
- [x] `LineFormatter` e `LineParser` (ida e volta: format → parse = original)
- [x] `RingBuffer<T, N>`
- [x] `TagLevelFilter`
- [x] Testes Unity para tudo, incluindo casos de borda (truncamento, tag longa, buffer cheio)
- [x] CI com sanitizers (ASan/UBSan/TSan) no núcleo (#42)
- **Pronto quando:** cobertura dos módulos do núcleo e CI verde → **release `v0.2.0`**.

---

## Fase 2 — com hardware (desde 06/nov)

**Ordem de trabalho combinada** (firmware primeiro: a placa é a maior incerteza; o host entra
quando o firmware passa a precisar dele):

1. ~~Chegada das placas (#9)~~ — feito em 06/nov
2. ~~Fechar o M1: sanitizers (#42) e release `v0.2.0`~~ — feito em 06/nov
3. ~~**Esqueleto do host** ("walking skeleton"): parser (#16), cores (#18) e `stream` mínimo
   (#15)~~
4. ~~M2 · parte 1 — captura e saída USB (#10, #11, #12), com uma tarefa de heartbeat~~
5. ~~Resto do M3 — filtros (#17), replay (#19), fixtures C++/Python (#20), sessão (#21)~~
6. ~~M2 · parte 2 — `stream` completo com filtros, app de demo e medição interna de jitter
   (#15, #13)~~; a medição com o analisador (#14) foi para o M6
7. ~~M5 no firmware: `CommandParser` (#27) e console (#28)~~ e release `v0.3.0` — 11/nov
8. ~~`esp-logcat shell` (#30), M4a (#22, #23), M4b, `log dump`/`log clear` no firmware (#29)~~
9. ~~**M5.5 · Toolchain** (combinado em 26/nov): build em ESP-IDF puro (ADR-013) e host em
   Rust (ADR-014), com o `esp-logcat dump`~~ e release `v0.5.0` — 05/dez; o host Python saiu
10. **Multi-board host** (#103–#107): o host em Rust lendo qualquer placa ESP com qualquer
    firmware ESP-IDF, várias ao mesmo tempo, começando pela #103 (sessões de referência de
    cada família). As imagens do manual refeitas pelo host em Rust (#130) entram aqui
11. M6, M7 (stretch)

Os blocos 🖥️ (M3, M4a, M5a) podem ser adiantados sempre que o trabalho com a placa travar.

### Chegada das placas 🔌 (#9)
- [x] Identificar a ponte UART e o chip da ponte (CH340K na UART0)
- [x] Identificar a porta USB-Serial-JTAG nativa (`VID_303A&PID_1001`)
- [x] Confirmar tamanho da flash (`esptool.py flash_id`): 4 MB embutida, XMC
- [x] Gravar o "hello" e ver saída na ponte UART
- [x] Ver saída na porta nativa (mesma saída nas duas portas)

### M2 · Captura e escrita 🔌 — parte 1 — `v0.3.0`
- [x] `IdfLogHook`, `FreeRtosLogQueue`, `WriterTask`, `UsbJtagSink`, `EspClock` (#10, #11, #12)
- [x] Proteção contra recursão e contador de descartes (#11, #12)
- [x] Interação com o filtro por tag do próprio IDF (`esp_log_level_set`) — ver #10. O comando
      `log level` (#28) mexe nos dois portões. Limitação: um `esp_log_level_set` chamado direto
      pela aplicação só mexe no do IDF, e o `TagLevelFilter` não fica sabendo

### M3 · Ferramenta host 🖥️ — `v0.3.0`
- [x] `parser.py`: formato do PRD (espelho do parser C++), formato nativo do ESP-IDF, resposta de comando, marcadores de dump e raw (#16)
- [x] `esp-logcat stream` mínimo (sem filtros): transporte serial com reconexão, estatísticas de `seq`, `ports` (#15, parte 1)
- [x] `filters.py` com sintaxe `TAG:L` (#17)
- [x] `render.py` com cores, devolvendo `rich.text.Text` (#18)
- [x] `esp-logcat tui` com Textual, depois dos filtros (H7, ADR-008, #56)
- [x] `esp-logcat replay <arquivo>` + fixtures em `tests/fixtures/` (#19)
- [x] Testes de compatibilidade: as mesmas linhas de exemplo validadas pelo parser C++ e pelo Python (#20, `conformance/`)
- [x] Sessão salva com a hora do PC (`--save`), reproduzida igual pelo `replay` (H6, #21)
- **Pronto quando:** `replay` de um log de exemplo filtra e colore corretamente.

### M2 · Captura e escrita 🔌 — parte 2 — `v0.3.0`
- [x] `esp-logcat stream` funcionando com a placa (as imagens do manual são sessões reais)
- [x] App de demo com tarefa crítica de 1 kHz alternando um GPIO, e varredura de carga de log em fases (#13)
- [x] Medição interna: a tarefa de 1 kHz mede o próprio atraso e a varredura reporta
      p50/p99/máx por fase (`TIMING`, #13). A medição externa e o X foram para o M6 (#14)

### M4a · Persistência — lógica 🖥️ — `v0.5.0`
- [x] Interface `FileSystem` + implementação fake em memória para testes (#22): o fake
      também simula partição cheia, falhas e queda de energia em qualquer ponto
- [x] `RotatingStore`: rotação, limite por arquivo, limite total, descarte, reparo do
      final rasgado com `DEL` + `\n`; `FileLineReader` para ler e contar as linhas (#23)
- **Pronto quando:** testes de rotação cobrindo encher, girar e descartar.

### M4b · Persistência — integração 🔌 — `v0.5.0`
- [x] `LittleFsFileSystem` (#24): o log na flash da placa, sync a cada 5 s, testes do
      adaptador na própria placa (`test_target_littlefs`)
- [x] `NvsBootStore` (#25): o contador de boots na NVS, no campo `boot` de toda linha e no `info`
- [x] Linha de boot com contador, motivo do reset e versão (reset pelo pino EN aparece como `POWERON` no C3 — ver `hardware.md`)
- [x] Política de flush (#26): a cada 5 s, depois de um ERROR (no máximo 1 sync/s), e o
      comando `log sync`; desgaste medido na placa (`hardware.md`)

### M5a · Console — lógica 🖥️
- [x] `CommandParser` para todos os comandos do PRD (F9), mais `info` e `stats` (#27)
- [x] Testes de comandos válidos, inválidos e com argumentos errados (casos compartilhados
      em `conformance/request_cases.tsv`)
- [x] `ReplyFormatter`: linhas de resposta e CRC-32 do bloco, conferidos contra
      `conformance/reply_cases.tsv` (ADR-012)

### M5b · Console — integração 🔌
- [x] Console na porta nativa, com 7 dos 9 comandos do F9 funcionando na placa (#28)
- [x] `log dump` e `log clear` no firmware (#29): um bloco por arquivo da flash; o clear apaga
      os arquivos e responde `busy` durante um dump
- [x] `esp-logcat shell`: um comando (com `--json`), prompt interativo com logs filtrados, ou
      pipe (#30) → **release `v0.4.0`**
- [ ] ~~`esp-logcat dump` no host Python~~ → vai para o M5.5, já em Rust (#101; o `Framer` da #30
      é o modelo do framer do `logcat-wire`)

### M5.5 · Toolchain 🖥️ — `v0.5.0`
Combinado em 26/nov/2026. Antes do M6 porque o custo das duas mudanças cresce com cada marco
feito do jeito antigo, principalmente o do host. A linguagem do firmware não muda (C++17,
ADR-005): muda o build, e entra uma API C na fronteira do componente.

**Firmware: ESP-IDF puro (ADR-013)**
- [x] Estrutura de componente: `components/esp32_logcat/` (`core/` + `port/`), `examples/demo/`,
      `test/host/`, `test/target/`; build com `idf.py`, PlatformIO removido (#91: componente,
      `examples/demo` e build com `idf.py`; #92: `test/host/` e o fim do PlatformIO;
      #93: `test/target/`)
- [x] Testes do núcleo em CMake + Unity + ctest, presets `native`, `asan` e `tsan` com os
      flags do ADR-005
- [x] Testes na placa (`test_target_littlefs`, `test_target_nvs`) como app de teste IDF
      (`firmware/test/target`, #93)
- [x] Variante de timing (#13/#14) como opção do Kconfig com `sdkconfig.timing`
- [x] API pública em C (`esp32_logcat.h`) e o exemplo `examples/c_minimal` (#94)
- [x] CI na imagem `espressif/idf` fixada; `CLAUDE.md`, `CONVENTIONS`, ADR-005 e subagentes
      sem `pio` (#95)
- **Pronto quando:** CI verde sem PlatformIO e a demo gravada e logando na placa com `idf.py`.

**Host: Rust (ADR-014, [PRD](../context/prd/rust-host.md))**
- [x] Workspace `host-rs/` (hoje `host/`: `logcat-wire`, `logcat-serial`, `esp-logcat`) e job Rust no CI
      (Linux e Windows)
- [x] `logcat-wire` passando em toda a `conformance/` (#96; mais quatro suítes: `classify`,
      `stream`, `frame`, `session`)
- [x] `ports` e `stream` com reconexão, DTR/RTS soltos na CH340K, linhas grudadas e filtros
      `TAG:L` (#97)
- [x] Detecção de reinício: linha `rst:` da ROM e, onde ela não chega, queda da porta +
      regressão do timestamp (#98)
- [x] Cores, `--time`, `--save` e `replay`, com sessões trocadas entre os dois hosts (#99)
- [x] `tui` com `ratatui`: mesmas teclas e linha de status da TUI Textual (#100)
- [x] `shell` e `dump` (CRC do bloco): o shell igual ao da #30, com casos compartilhados das
      respostas (`exchange_cases.tsv`); o `dump` grava só os arquivos com CRC conferido (#101)
- [x] Host Rust oficial: Python aposentado, `host-rs/` → `host/`, binários para Windows,
      Linux e macOS nos releases, manuais reescritos (#102)
- **Pronto quando:** critérios do [PRD do host em Rust](../context/prd/rust-host.md) §6 →
  **release `v0.5.0`**.

### M6 · Robustez 🔌
- [ ] `RtcLastWords` com mágico + CRC
- [ ] Teste: `crash panic` e `crash wdt` → próximo boot mostra motivo e últimas linhas
- [ ] Teste de corte de energia (desligar a USB durante logs intensos, repetir N vezes)
- [ ] **Medição:** jitter com analisador lógico (PulseView), conferindo a medição interna da
      #13; definir o X do critério 3 (#14)
- [ ] Validar todos os critérios de aceite do PRD
- **Release v1.0.0** com GIF no README

### M7 · Core dump (stretch) 🔌
- [ ] Core dump em flash e instruções de análise no PC

---

## Depois da v1

Combinado em 07/nov/2026. O projeto é open source e pensado para o público em geral: quem
adota adapta ao seu produto. O host em Go saiu desta tabela em 26/nov: o host em Rust foi
antecipado para o M5.5 (ADR-014). A ordem segue as dependências: multichip primeiro, porque a
telemetria vira só mais um `Sink` sobre ele. Os ADRs 009 e 011 estão como **proposta** e viram
"aceita" quando a versão começar.

| Versão | Ideia | Por quê | Decisão |
|--------|-------|---------|---------|
| v1.x | Log e console pela rede: Wi-Fi (TCP/WebSocket, mDNS) e BLE (GATT), o mesmo protocolo do cabo. Zigbee/Thread precisam do rádio 802.15.4 (C6/H2), então ficam na v2 | O rádio é o diferencial do ESP: ver a placa sem cabo | #85 (precisa de um PRD v1.x antes) |
| v1.1 | Core dump, comando `log grep` no dispositivo | — | — |
| v2 | Componente ESP-IDF multichip (família Espressif) publicado no IDF Component Registry | O chip muda de produto para produto | ADR-009 · [PRD v2](../context/prd/v2-multichip.md) · marco `v2 · Multichip component` (#108–#116) |
| ~~v2.x~~ | ~~Host em Go~~ → host em Rust, antecipado para o M5.5 | Instalar sem Python nem `.venv`; o custo de portar cresce a cada marco | ADR-014 (substitui o ADR-010) · [PRD](../context/prd/rust-host.md) |
| v1.x | Host para várias placas: qualquer família ESP e qualquer firmware ESP-IDF, vários dispositivos ao mesmo tempo (identidade pelo MAC, não pela COM) | Bancada com várias placas; o host já lê o `blink` de fábrica da C6; base para a rede | Marco `Multi-board host` (#103–#107), depois do M5.5 |
| v3 | Crate Rust `no_std` (`esp-hal`) com o mesmo formato de linha | Logcat para firmware em Rust; prova que o formato independe da linguagem | ADR-011 · [PRD v3](../context/prd/v3-rust-telemetry.md) |
| v3 | Envio via MQTT (Wi-Fi), telemetria e métricas (heap, uptime, resets) + formato binário/tokenizado | **MLOps**: monitorar drift de sensores em campo; o binário economiza banda | [PRD v3](../context/prd/v3-rust-telemetry.md) (rascunho, sem ADR) |
| v4 | Outros fabricantes (STM32, RP2040, nRF…) e versão mínima para CH32V003 (só ring buffer + UART) | Multichip além da Espressif; pode exigir renomear o projeto | — |
| backlog | Assinatura/encadeamento por hash dos logs | Valor probatório em perícia (ADR-007) | — |

### Placas da v2 (ADR-009)

| Chip | O que traz para o teste | Situação |
|------|--------------------------|----------|
| ESP32-C3 | RISC-V single-core sem atômicos nativos, USB-Serial-JTAG | DevKitM-1 em uso (`hardware.md`) |
| ESP32 | Dual-core Xtensa, só UART (sem USB nativa), memória RTC | disponível, sem bring-up |
| ESP32-S3 | Dual-core Xtensa, USB-Serial-JTAG + USB-OTG, PSRAM | a comprar |
| ESP32-C6 | RISC-V com atômicos nativos, LP RAM, Wi-Fi 6 | a comprar |
| ESP32-P4 | Dual-core RISC-V, USB-OTG HS, sem rádio | a comprar (confirmar a revisão suportada pelo IDF) |

Fora: ESP32-S2 e modelos mais antigos. Chips novos entram um de cada vez, cada um com seu
bring-up.
