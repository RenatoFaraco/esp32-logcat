# Convenções — esp32-logcat

> Regras de como o código, os commits e os documentos são escritos.
> Na dúvida: consistência com o que já existe no repositório vence preferência pessoal.

## 1. Idioma

- **Código, nomes, comentários no código, mensagens de commit, issues:** inglês.
- **Documentos em `docs/`:** português na fase de desenvolvimento; `README.md` em inglês (portfólio/SEO).

## 2. Git

### Branches
- `main` sempre compilando e com CI verde.
- Trabalho em `feat/<assunto>`, `fix/<assunto>`, `docs/<assunto>`, `chore/<assunto>`.
- Merge via Pull Request, mesmo trabalhando sozinho (histórico limpo + CI antes de entrar).

### Commits — Conventional Commits
```
<tipo>(<escopo opcional>): <resumo no imperativo, ≤ 72 caracteres>

<corpo opcional: o porquê, não o como>
```
Tipos: `feat`, `fix`, `test`, `refactor`, `docs`, `build`, `ci`, `chore`, `perf`.
Escopos sugeridos: `core`, `fw`, `host`, `ci`, `docs`.

Exemplos:
```
feat(core): add LineParser with round-trip tests
fix(fw): avoid recursion when LittleFS logs inside writer task
perf(fw): reduce LogRecord to 160 bytes
```

Um commit = uma mudança coerente que compila e passa nos testes.

### Versões
- SemVer (`v0.x.y` até a v1.0.0). Tag ao fim de cada marco relevante.
- `CHANGELOG.md` no formato *Keep a Changelog*, atualizado a cada release.

## 3. C++ (firmware)

### Base
- C++17, `-Wall -Wextra -Werror` no `native`; `-fno-exceptions -fno-rtti` no alvo.
- **Sem alocação dinâmica** (`new`, `malloc`, `std::string`, `std::vector`) no caminho de log
  após a inicialização. Preferir arrays de tamanho fixo e templates com capacidade em parâmetro.
- Tipos de largura fixa (`uint32_t`, `size_t`), `enum class`, `constexpr` em vez de `#define`.
- Headers com `#pragma once`. Tudo no namespace `logcat`.
- Formatação automática com `.clang-format` (baseado em Google, indentação 4, coluna 100).

### Nomes
| Elemento | Estilo | Exemplo |
|----------|--------|---------|
| Tipos, classes, structs, enums | `PascalCase` | `RingBuffer`, `LogLevel` |
| Funções, métodos, variáveis | `snake_case` | `write_line()`, `boot_count` |
| Membros privados | `snake_case_` | `head_`, `capacity_` |
| Constantes `constexpr` | `kPascalCase` | `kMaxTagLen` |
| Valores de `enum class` | `PascalCase` | `LogLevel::Warn` |
| Arquivos | `snake_case` | `ring_buffer.hpp`, `ring_buffer.cpp` |

### Organização
- Núcleo: `components/esp32_logcat/core/include/logcat/<modulo>.hpp` + `core/src/<modulo>.cpp`.
- Nenhum `#include` de `esp_*`, `freertos/*`, `driver/*` ou LittleFS no núcleo.
- Adaptadores em `components/esp32_logcat/port/`, um par `.hpp/.cpp` por adaptador; um adaptador de uma linha
  só, sem estado nem inicialização (ex.: `EspClock`), pode ficar só no `.hpp`.

### Tags de log
- Maiúsculas, curtas (≤ 15 caracteres), uma por módulo: `static constexpr const char* TAG = "PRESSURE";`
- Tag reservada do sistema: `LOGCAT`. Último suspiro: `LASTWORDS`.

### Níveis — quando usar
| Nível | Uso |
|-------|-----|
| E | Falha que impede a função de continuar; força flush |
| W | Situação anormal recuperada (retry, valor fora da faixa) |
| I | Eventos de ciclo de vida (boot, conexão, mudança de estado) — pouco frequentes |
| D | Detalhe para depuração; desligado por padrão em produção |
| V | Rastreamento fino (cada amostra, cada byte) |

Nunca logar segredos (senha de Wi-Fi, chaves, tokens).

## 4. Rust (host)

- Versão fixada em `host/rust-toolchain.toml`; `cargo fmt` e `cargo clippy` sem avisos
  (`-D warnings`, `--locked` no CI).
- `unsafe` proibido. `unwrap`, `expect`, `panic!` e índice direto, só em testes: entrada da placa
  nunca causa pânico.
- `logcat-wire` é `no_std` + `alloc`, sem dependências (ADR-014 §7; o CI compila para RISC-V).
- Lógica (parser, filtros, troca do console) sem I/O e com o relógio injetado → testável sem
  placa. Texto da placa é dado: nunca vira sequência de controle no terminal.
- O binário do Windows leva o runtime de C (`host/.cargo/config.toml`): roda num PC limpo.

### Python (o que sobrou)

- Só os geradores de `conformance/` e os `scripts/`, Python ≥ 3.12, sem pacote nem ambiente
  próprio. `ruff check` e `ruff format` (regras em `ruff.toml`, linha 100) nos geradores.

## 5. Testes

| Onde | Ferramenta | Comando |
|------|-----------|---------|
| Núcleo C++ | Unity + ctest (presets do CMake) | `cd firmware/test/host && cmake --preset native && cmake --build --preset native && ctest --preset native` |
| Núcleo C++ sob ASan+UBSan | Unity + sanitizers | o mesmo com o preset `asan` (só Linux/CI) |
| Núcleo C++ sob TSan | Unity + sanitizer | o mesmo com o preset `tsan` (só Linux/CI) |
| Adaptadores na placa (LittleFS, NVS) | app de teste do IDF + Unity | `cd firmware/test/target && idf.py -p COMx flash monitor` (pela CH340K; formata a partição `logs`) |
| Host | cargo | `cd host && cargo test` |
| Casos compartilhados | os geradores | `python conformance/make_<suíte>_cases.py` (o CI falha se o TSV mudar) |

- **Casos compartilhados do formato (`conformance/`):** `make_line_cases.py` escreve à mão o
  esperado de cada linha (wire-format §1) e gera `line_cases.tsv`, lido por `test_conformance` (C++,
  parser + ida e volta pelo formatter) e pelos testes do `logcat-wire` (Rust). Nenhum parser é o
  oráculo. Mudou o formato: edite o gerador, gere o TSV de novo e faça todos os lados passarem
  no mesmo commit; o job `conformance` do CI falha se um TSV não for o que o gerador escreve.
  As suítes `classify`, `stream`, `frame` e `session` (#96) são só do host: classificação ao
  vivo, continuidade do `seq`, blocos e arquivo de sessão.
  `filter`, `screen` e `pipeline` (#97) também: filtros, linha na tela e o caminho inteiro, com
  o texto dos avisos e do resumo.
  `replay` e `save` (#99): um arquivo até a tela, e o que o `--save` grava. `restart` (#98) e
  `exchange` (#101): reinícios e a troca do console.
  Até a v0.4.0 o host Python lia os mesmos casos; por isso uma sessão gravada por ele é lida
  igual pelo host em Rust.
- Sanitizers rodam no CI (Linux); o MinGW do Windows não tem o runtime. Teste que existe para
  pegar leitura fora do buffer, `bool` inválido ou corrida de dados só prova algo sob eles.

- Nome do teste descreve o comportamento: `test_ring_buffer_overwrites_oldest_when_full`.
- Bug corrigido → teste que reproduz o bug entra no mesmo commit.
- Capturas reais da placa em `host/tests/fixtures/` (boots, resets pelas duas portas): o
  `replay` as lê, e o CI do release as usa como teste de fumaça dos binários.

## 6. Documentação

- Mudou o comportamento → atualizar o documento correspondente no mesmo PR.
- `ROADMAP.md`: marcar itens concluídos ao fechar cada PR.
- Decisões não óbvias → ADR em `docs/context/decisions/NNN-titulo-curto.md`:

```markdown
# ADR-NNN: <título>
- Status: proposta | aceita | substituída por ADR-XXX
- Data: AAAA-MM-DD

## Contexto
<qual problema/força motivou a decisão>

## Decisão
<o que foi decidido>

## Consequências
<ganhos, custos, o que fica mais difícil>
```
