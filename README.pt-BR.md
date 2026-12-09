# REA Memory Expansion (RME)

[![Licença: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Plataforma: Windows 11](https://img.shields.io/badge/Platform-Windows%2011%20x64-0078D4.svg)](#requisitos)
[![Status: Experimental Alpha](https://img.shields.io/badge/Status-Experimental%20v0.1.0--alpha.1-orange.svg)](#limitações)

> **Idioma:** [English](README.md) | Português (Brasil)

O **REA Memory Expansion (RME)** é um projeto experimental Open Source de pesquisa em sistemas operacionais para **Windows 11**, focado em utilizar armazenamento **NVMe** como uma camada adicional de páginas de memória segura, mensurável e reversível abaixo da RAM física.

---

## Motivação

O alto custo da memória RAM DDR4 e DDR5 tem dificultado a atualização de computadores para milhões de usuários, enquanto muitos desses equipamentos já possuem SSDs NVMe rápidos com dezenas ou centenas de gigabytes livres.

O RME nasce para pesquisar alternativas reais, abertas e tecnicamente honestas que aproveitem melhor o hardware existente — sem promessas falsas e sem comprometer a segurança do Windows 11.

---

## O que o RME É (e o que NÃO É)

> [!IMPORTANT]
> **Transparência Técnica:**  
> - Armazenamento NVMe **não é** memória RAM DDR4/DDR5 (a latência do NVMe é da ordem de dezenas de microssegundos, contra dezenas de nanossegundos da DRAM).  
> - O RME **não** adiciona módulos físicos de RAM à placa-mãe.  
> - O RME **não** falsifica informações de SMBIOS, WMI, BIOS ou Gerenciador de Tarefas.  
> - Na fase inicial `v0.1.0-alpha.1` (espaço de usuário), o RME **não** amplia transparentemente a RAM global de programas `.exe` arbitrários do Windows; o motor atua via API/protótipo controlado.

---

## Arquitetura e Funcionamento

Após pesquisar três arquiteturas ([docs/architecture.md](docs/architecture.md)) e registrar decisões formais ([docs/adr/](docs/adr/)), foi escolhida a **Arquitetura A — Motor de Memória em Espaço de Usuário**, construída em **Rust**:

| Crate | Responsabilidade |
| :--- | :--- |
| [`rme-core`](crates/rme-core) | Motor em camadas: cache limitado em RAM física, despejo em lote (`CLOCK`/`LRU`), `pin/unpin`, compressão `FastLz` com I/O parcial de setores, prefetcher sequencial, checksum `CRC32C` e recuperação após queda via superbloco duplo + journal |
| [`rme-storage-win32`](crates/rme-storage-win32) | Diagnóstico Windows 11, backends não-bufferizados **`CreateIoRing`** + **IOCP** (`Win32BestStore`) e arena virtual de processo único **`RmeVirtualArena`** (`VirtualAlloc` + VEH) |
| [`rme-ffi`](crates/rme-ffi) | Biblioteca C/C++ ABI (`cdylib` / `staticlib`) e cabeçalho [`rme.h`](crates/rme-ffi/include/rme.h) |
| [`rme-ui`](crates/rme-ui) | Painel de controle gráfico nativo em Windows 11 (Modo Escuro, PT-BR) com exportação diagnóstica |
| [`rme-setup`](crates/rme-setup) | Instalador e desinstalador reversível em espaço de usuário (`%LOCALAPPDATA%\RME`) sem resíduos |
| [`rme-bench`](crates/rme-bench) | Suíte reproduzível comparando RAM física, `CreateFileMappingW`, IOCP, `IoRing`, `64K FastLz` e `RmeVirtualArena` |
| [`rme-cli`](crates/rme-cli) | Painel de diagnóstico e protótipo controlado em **Português Brasileiro (PT-BR)** |

### Por que Espaço de Usuário Primeiro?
- **Compatível com a segurança do Windows 11:** Funciona normalmente com **Secure Boot**, **Windows Defender**, **VBS** e **Integridade de Memória (HVCI)** ativos.
- **Sem privilégios administrativos:** O motor principal e os benchmarks operam com conta padrão.
- **100% Reversível:** Basta remover os arquivos do projeto para não deixar drivers, serviços ou alterações de inicialização.

---

## Resultados Medidos (`Fase 2`)

Medições reais no Windows 11 Pro Build `26300` (AMD Ryzen 7 5700X, 16 GiB DDR4-2667, SSD NVMe `CT1000P3SSD8` 1 TB, carga de 32 MiB com cache RAM limitado a 8 MiB):

- **RME (Windows 11 `IoRing`, Lote=32, 4 KiB Raw):** `80,97 MB/s` escrita seq. | `45,60 MB/s` leitura seq. | `11.059 IOPS` leitura aleatória 4K (`p50 = 64 µs`, `p95 = 64 µs`), `69,03%` cache hit (`468 ms` CPU).
- **RME (Windows 11 `IoRing`, Lote=16, 64 KiB `FastLz` Setor Parcial):** **`288,88 MB/s` escrita seq. | `288,40 MB/s` leitura seq.**, `6,13 MiB` gravados no NVMe (`6,41×` taxa de compressão).
- **RME (`RmeVirtualArena` VEH, janelas 64 KiB, 16M/4M hot):** `236,87 MB/s` escrita seq. | `289,57 MB/s` leitura seq. (`512` falhas VEH tratadas).
- **ABI C (`c_smoke_test.c`) e Segurança:** Aprovado em teste MSVC `cl.exe`, recuperação após queda (`32/32` páginas), detecção de corrupção por checksum e bloqueio automático de margem mínima (15% livres).

Veja a análise completa em [docs/benchmarks.md](docs/benchmarks.md).

---

## Requisitos

- **Sistema:** Windows 11 64-bit (Build 22621+ recomendado; validado no Build 26300)
- **Armazenamento:** SSD NVMe recomendado (discos SATA/HDD exibem alerta) com mínimo de 15% de espaço livre de segurança
- **Compilação:** Rust (`rustc` / `cargo` edition 2024) + Visual Studio Build Tools 2022 e Windows 11 SDK

---

## Como Compilar, Testar e Executar

```powershell
# Clonar repositório
git clone https://github.com/caiorichardson/RME.git
cd RME

# Executar análise estática e testes automatizados
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Executar painel diagnóstico em PT-BR (somente leitura, não reserva espaço em disco)
cargo run --release -p rme-cli

# Executar protótipo controlado (com confirmação explícita e remoção automática ao final)
cargo run --release -p rme-cli -- --reserve-mb 32 --ram-cache-mb 8 --confirm-reserve

# Abrir painel gráfico em PT-BR ou instalador reversível
cargo run --release -p rme-ui
cargo run --release -p rme-setup

# Validar ciclo instalação -> atualização -> desativação -> desinstalação sem resíduos
powershell -ExecutionPolicy Bypass -File scripts/verify-vm-lifecycle.ps1

# Executar benchmarks reproduzíveis
cargo run --release -p rme-bench -- --dataset-mb 32 --ram-cache-mb 8
```

---

## Instalação e Desinstalação

- **Versão Atual (`v0.1.0-alpha.1`):** Execução portátil a partir do código-fonte. Nenhum driver, serviço ou chave de inicialização é instalado.
- **Como Desinstalar:** Exclua a pasta clonada `RME` e, se tiver criado um arquivo `.rme` manual, execute `rme-cli --cleanup --path <arquivo>`.
- **Instalador Gráfico (Fase 3):** Especificado em [docs/installer-plan.md](docs/installer-plan.md), com validação obrigatória em máquinas virtuais Windows 11 com snapshots.

---

## Segurança

O RME proíbe desativar Secure Boot, Defender, VBS ou HVCI, não altera `bcdedit` nem `pagefile.sys`, e nunca executa escrita destrutiva em disco físico. Consulte [SECURITY.md](SECURITY.md) para detalhes completos do modelo de ameaças e limitações.

---

## Limitações Atuais

1. Uso via API/CLI experimental em espaço de usuário (sem expansão transparente global do sistema nesta fase).
2. O despejo unitário (`QD1`) de páginas 4 KiB realiza escrita síncrona de metadados por página (otimização em lote + `CreateIoRing` planejada para a Fase 2).
3. Temperatura e desgaste SMART podem aparecer como indisponíveis sem elevação administrativa no Windows 11.
4. Os arquivos `.rme` não aplicam criptografia própria nesta versão alpha (recomenda-se BitLocker para dados sensíveis).

---

## Como Contribuir

Contribuições técnicas responsáveis são bem-vindas! Leia [CONTRIBUTING.md](CONTRIBUTING.md) e [ROADMAP.md](ROADMAP.md) antes de enviar um Pull Request.

## Licença

Distribuído sob a [Licença MIT](LICENSE).
