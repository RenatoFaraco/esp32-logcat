# esp32-logcat — contexto para o Claude

Sistema de logs persistente para firmware embarcado, estilo `adb logcat`.
Leia o PRD da versão corrente (`docs/context/prd/v1.md`) e, se a tarefa toca o que passa
pela serial ou pela flash, a spec do fio (`docs/context/spec/wire-format.md`) antes de
qualquer tarefa de implementação.

## Sobre o dono
Renato: engenheiro eletricista, forte em Python/data science, aprendendo embarcados
profissionais. Atue como mentor: explique o porquê das decisões de firmware
(concorrência, memória, flash, ISR). Português nas explicações; código, nomes e
commits em inglês.

## Ambiente
- Windows nativo (não WSL) para firmware — USB funciona direto.
- ESP-IDF 6.1.1 e CMake no VS Code. Rust pelo rustup (versão fixada em
  `host/rust-toolchain.toml`). Python 3.12 só para os geradores de `conformance/` e os `scripts/`.
- Placa alvo: ESP32-C3 rev v0.4 com 4 MB de flash embutida e duas USB-C: uma no
  USB-Serial-JTAG nativo, outra numa ponte CH340K na UART0. Hardware chegou em 06/nov/2026;
  fatos, portas e armadilhas em `docs/context/hardware.md` (leia antes de mexer em gravação/serial).
- Portas neste PC: COM10 = CH340K (UART0; era COM5 até meados de nov/2026), COM6 =
  USB-Serial-JTAG nativo (via hub). O número da
  COM muda de máquina para máquina: nunca fixar em arquivo do projeto.
- Firmware em ESP-IDF puro, 6.1.1 (ADR-013): `idf.py` em `firmware/examples/demo`. IDF em
  `C:\esp\v6.1.1\esp-idf`, ferramentas em `C:\Espressif\tools` (EIM); ativar no PowerShell com
  `. 'C:\Espressif\tools\Microsoft.v6.1.1.PowerShell_profile.ps1'` (o atalho "IDF_v6.1.1_Powershell"
  faz o mesmo). Núcleo e host continuam testados no PC (presets do CMake em
  `firmware/test/host`, rodados nesse mesmo terminal; `cargo test`); a placa valida adaptadores.

## Estrutura
```
esp32-logcat/
├── CLAUDE.md
├── README.md
├── LICENSE                   MIT
├── .gitignore
├── .claude/
│   ├── agents/               subagentes do projeto (ver "Subagentes")
│   └── settings.json         permissões dos comandos de teste
├── .github/
│   ├── workflows/ci.yml      testes native + host (cargo) + conformance + validação dos templates
│   ├── workflows/release.yml binários do host por SO; com tag v*, o rascunho do Release
│   └── ISSUE_TEMPLATE/       formulários de issue
├── conformance/              casos do fio lidos pelo C++ e pelo Rust (geradores em Python)
├── ruff.toml                 regras do Python que sobrou (conformance/, scripts/)
├── scripts/                  github_bootstrap.py (GitHub), serial_capture.py (boot nas 2 portas)
├── docs/                     índice em docs/README.md
│   ├── project/              como trabalhamos: MANUAL (pt/en), CONVENTIONS, ROADMAP, imagens
│   └── context/              o que o sistema é e por quê
│       ├── prd/          um PRD por versão: v1 (corrente), v2, v2.x, v3 (rascunhos)
│       ├── spec/         wire-format.md: linha de log, respostas, dump, sessão
│       ├── ARCHITECTURE.md
│       ├── hardware.md       placa real: chip, flash, portas, armadilhas
│       └── decisions/        ADRs curtos (uma decisão por arquivo)
├── firmware/                 ESP-IDF puro (ADR-013)
│   ├── components/esp32_logcat/   o componente publicável (README.md: API e sdkconfig exigido)
│   │   ├── include/          esp32_logcat.h: a API pública em C (o único header público)
│   │   ├── core/             núcleo C++ SEM dependência do ESP-IDF (include/logcat/, src/)
│   │   └── port/             adaptadores IDF/FreeRTOS/LittleFS e a implementação da API
│   ├── examples/demo/        projeto IDF da app de demo (C++, só pela API): main/,
│   │                         sdkconfig.defaults, sdkconfig.timing, partitions.csv, components/logcat_demo
│   ├── examples/c_minimal/   o menor projeto em C: o que um usuário copia
│   └── test/
│       ├── host/             testes do núcleo no PC: CMake + Unity + ctest (presets native/asan/tsan)
│       └── target/           testes na placa: app de teste do IDF (LittleFS, NVS)
└── host/                     ferramenta `esp-logcat` em Rust (ADR-014), workspace Cargo
    ├── crates/logcat-wire/   formato do fio, sem I/O, no_std + alloc
    ├── crates/logcat-serial/ portas, abertura sem reset, reconexão
    ├── crates/esp-logcat/    a CLI: stream, replay, tui (ratatui), shell, dump
    └── tests/fixtures/       capturas reais da placa (replay, testes)
```

## Regras de arquitetura
- Núcleo (`components/esp32_logcat/core`) não inclui nada de `esp_*`, `freertos/*` ou LittleFS.
  Dependências de plataforma entram por interfaces (ports & adapters).
- Quem loga nunca bloqueia: só enfileira. Formatação e I/O ficam na tarefa escritora.
- Nada de alocação dinâmica no caminho de log depois da inicialização.
- C++17, sem exceções nem RTTI no firmware.
- Formato no fio definido em `docs/context/spec/wire-format.md` (§1 linha de log, §2–§3
  console e dump, §4 sessão) — mudança de formato exige atualizar a spec, o parser do host
  e os testes dos dois lados no mesmo commit, a começar pelos casos compartilhados
  (`conformance/make_line_cases.py` → `line_cases.tsv`, `make_request_cases.py` →
  `request_cases.tsv`, `make_reply_cases.py` → `reply_cases.tsv`).
- "PRD" sem versão quer dizer o PRD da v1 (`prd/v1.md`); os IDs F1–F9 e H1–H7 são dele.

## Fluxo de trabalho
1. Plano antes de editar (modo de planejamento) para qualquer coisa além de ajuste trivial.
2. Uma tarefa por vez, ligada a um marco do PRD (M0…M7).
3. Teste primeiro quando der (núcleo e host). Rodar:
   - `cmake --preset native && cmake --build --preset native && ctest --preset native`
     (em `firmware/test/host`, no PowerShell do ESP-IDF)
   - `cargo test` (em `host/`), mais `cargo fmt --check` e `cargo clippy --all-targets -- -D warnings`
   - mudou um gerador de `conformance/`: rodar o `make_*_cases.py` e commitar o TSV junto
   - Na placa, quando o pedido mexe nos adaptadores de flash ou NVS: `idf.py -p COMx flash
     monitor` em `firmware/test/target`, pela CH340K (a saída do Unity sai na UART0). Formata
     a partição `logs`: regrave a demo depois.
4. Commit pequeno por passo que funciona, mensagem convencional (`feat:`, `fix:`, `test:`…).
5. Nunca commitar segredos (Wi-Fi, chaves) — usar arquivo local ignorado pelo Git.

## Subagentes (`.claude/agents/`)
| Agente | Quando delegar | Pode |
|--------|----------------|------|
| `test-runner` | Depois de mudar `firmware/` ou `host/`; antes de commitar | Rodar os testes do núcleo e do host (cargo) e os geradores da conformance (alvo só se o componente, a demo ou o build mudou) |
| `firmware-reviewer` | Depois de escrever/alterar C++ em `firmware/`, antes do PR | Só ler |
| `host-reviewer` | Depois de escrever/alterar Rust em `host/`, antes do PR | Só ler |
| `persistence-auditor` | Mudou formato da linha, parser, buffer, flash, NVS, RTC ou partições | Só ler |
| `milestone-checker` | Antes de fechar marco ou abrir PR de release | Só ler |

Revisores e auditores não editam: os achados voltam para a conversa principal, que decide
e corrige. Mudou uma regra do projeto (CLAUDE.md, CONVENTIONS, PRD)? Revise os prompts dos
agentes no mesmo PR.
