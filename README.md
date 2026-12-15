# comb

<p align="center">
  <a href="https://github.com/seanchenxi/comb/releases/latest"><img src="https://img.shields.io/github/v/release/seanchenxi/comb?sort=semver" alt="Latest release"></a>
  <a href="https://github.com/seanchenxi/comb/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/seanchenxi/comb/ci.yml?branch=main&label=ci" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/seanchenxi/comb" alt="License"></a>
</p>

Sync the memories of your coding agents (Claude Code and GitHub Copilot)
across machines, through a private git repository you own.

## Description

Coding agents learn as you work: Claude Code keeps an *auto memory* per
project and a `CLAUDE.local.md`, Copilot keeps a local memory store. All of it
stays on the machine where it was written. Switch laptops, or work from two,
and each agent starts again from what that machine alone has seen.

`comb` is a small, one-shot CLI that moves that memory through a git **vault**.
For each project it collects the local memory of every agent, turns it into
canonical Markdown entries, does a three-way merge with the vault, then commits
and pushes with your system `git`. The other way round, it renders the vault
into the files each agent reads, including Claude's memories for Copilot.

Two Claude Code hooks run it for you: `pull` when a session starts, `push` when
it ends. Every run is idempotent, has a `--dry-run`, and never deletes a file
it did not write.

What it is not: a hosted service, a shared team memory, or an encryption
layer. The vault is a plain git repository and, for now, its content is stored
**in clear** (see [Security](#security)).

## Getting started

### Prerequisites

- `git` on `PATH`.
- SSH or HTTPS access to an **empty private** repository that will be the vault.

### Installation

macOS and Linux (installs into `~/.local/bin`):

```sh
curl -fsSL https://raw.githubusercontent.com/seanchenxi/comb/main/install.sh | sh
```

Windows (PowerShell, installs into `%LOCALAPPDATA%\comb\bin` and adds it to the
user `PATH`):

```powershell
irm https://raw.githubusercontent.com/seanchenxi/comb/main/install.ps1 | iex
```

The installers download the prebuilt binary from the latest
[release](https://github.com/seanchenxi/comb/releases) and check its SHA-256.
Set `COMB_VERSION=v0.1.0` to pin a version, `COMB_INSTALL_DIR=...` to choose
another directory:

```sh
curl -fsSL https://raw.githubusercontent.com/seanchenxi/comb/main/install.sh | COMB_VERSION=v0.1.0 sh
```

Binaries are published for macOS (Apple Silicon, Intel), Linux (x86_64, arm64,
static) and Windows (x86_64, arm64). To build from source with
[Rust](https://rustup.rs):

```sh
cargo install --git https://github.com/seanchenxi/comb
```

### Usage

```sh
comb init --vault git@github.com:me/agent-memory.git   # once per machine
cd ~/code/my-project
comb link            # project identity from `origin` (no origin or no git: see below)
comb push            # collect and send the local memory
comb pull            # on another machine: install the memory from the vault
comb hooks install   # SessionStart -> pull, SessionEnd -> push
comb doctor          # diagnostics
```

A project does not need to be a git repository. Outside git, `comb link`
links the current directory, named after the argument (`comb link notes`),
else the `name` in `.comb.yaml`, else the folder name: the same name on two
machines is the same project. In a git repository without a recognised
`origin`, give a name: `comb link <name>`.

`comb hooks install` adds two hooks to `~/.claude/settings.json`:
`SessionStart` runs `comb pull --quiet --timeout 3`, `SessionEnd` runs
`comb push --if-changed --background`. A hook never fails a session: it exits 0
and prints a warning. Hooks only act in a project already linked with
`comb link`; anywhere else they do nothing.

| Command | What it does |
|---|---|
| `comb init --vault <url>` | Clone the vault, or initialise it if the remote is empty, and write the config |
| `comb link [name] [--global]` | Link the current directory to a project; `--global` for the shared `_global` memory |
| `comb ls` | List the projects in the vault |
| `comb pull [--agent A] [--quiet] [--timeout s]` | Fetch the vault and render the memory locally |
| `comb push [-m msg] [--if-changed] [--background]` | Collect, merge, commit, push |
| `comb sync` | `pull`, then `push` |
| `comb status` | Local and remote changes, conflicts, unpushed commits |
| `comb diff` | Differences between the local memory and the vault |
| `comb render [agent] [--force]` | Regenerate the files rendered for an agent |
| `comb hooks install\|uninstall\|status` | Manage the Claude Code hooks |
| `comb doctor` | Check git, vault, Claude memory, Copilot mode, hooks and conflicts |

Global options: `--dry-run` (write nothing), `--json`, `--project <ID>`.
Exit codes: `0` ok, `1` error, `2` unresolved conflict. Hook commands
(`pull --quiet`, `push --background`) always exit `0`.

### Configuration

`config.yaml` holds the machine settings:

```yaml
vault: git@github.com:me/agent-memory.git
auto:
  pull_on_start: true    # false: the SessionStart hook does nothing
  push_on_change: true   # false: the SessionEnd hook does nothing
copilot_write_store: false
```

| OS | Config | State and vault clone |
|---|---|---|
| macOS | `~/Library/Application Support/comb/config.yaml` | `~/Library/Application Support/comb/` |
| Linux | `~/.config/comb/config.yaml` | `~/.local/state/comb/`, clone in `~/.local/share/comb/vault/` |

A `.comb.yaml` at the root of a project holds data only, never a command:

```yaml
name: my-project
agents: [claude-code]
exclude: [personal-notes, draft]   # entry slugs (file name without .md)
```

An excluded entry is never collected, pushed, rendered or removed locally.

Environment variables:

| Variable | Effect |
|---|---|
| `COMB_HOME=<dir>` | Use `<dir>/config`, `<dir>/state`, `<dir>/data` instead of the defaults |
| `COMB_GIT_TIMEOUT=<seconds>` | Bound each network git call (default 60 s; `pull --timeout` wins) |

Network git calls run with `ssh -o BatchMode=yes`, so a hook never hangs on a
passphrase prompt, unless you already set `GIT_SSH_COMMAND`, `GIT_SSH` or
`core.sshCommand`. Use `ssh-agent` for a protected key.

## Agents

**Claude Code.** comb reads and writes the project's auto memory directory and
`MEMORY.md`, where it only regenerates the index lines
(`- [name](<slug>.md) — description`) and keeps every other line in place.

**GitHub Copilot.** Enable `chat.copilot.memory.local.enabled` in VS Code.
By default comb only **reads** `.github/copilot-memories.jsonl`. Memories
missing from that store, such as Claude's or another machine's, are rendered
into `.github/instructions/comb-memory.instructions.md` (`applyTo: "**"`,
16 KiB budget). The store format is not publicly documented; see
[docs/copilot-memory-format.md](docs/copilot-memory-format.md) before turning
on `copilot_write_store`.

comb never commits a file in your project: in a git repository, every file it
writes there is added to `.git/info/exclude`.

## Conflicts

When the same entry changed on both sides in the same place, comb keeps both
versions between `<<<<<<<` / `>>>>>>>` markers in the Claude memory file. The
entry is not rendered for Copilot, `comb status` and `comb doctor` report it,
and `comb push` / `comb sync` exit with code `2` without pushing until the
markers are gone. Edit the file (`comb doctor` prints where it is), keep the
text you want, remove the markers, then run `comb push`.

## Safety

- A missing memory directory or an unreadable entry never counts as a deletion.
- An unreadable memory file (bad frontmatter, invalid UTF-8, invisible
  characters) is never overwritten or removed, even by `render --force`.
- A rendered file you edited by hand is not replaced; `comb render --force`
  replaces it.
- An operation that would delete at least 3 memories and more than half of a
  project's entries is skipped with a warning.
- Entries carrying invisible characters (zero-width, bidi, Unicode tags) are
  refused.
- Offline, everything works on the local clone; the next online `push` or
  `sync` sends the pending commits.
- Concurrent pushes are serialised by a lock.
- Vault commit messages never contain the project name:
  `memory(<id8>): <action> <n> entries from <host>`.

## Security

The vault currently stores entries **in clear**, and git history keeps them
forever. Use a **private** repository dedicated to comb, and do not let
secrets end up in your agents' memory. Encryption is planned; it will start
from a new vault rather than convert an existing one.

## Limitations

- No encryption yet.
- The Copilot store format is inferred; writing into it is off by default.
- No `comb unlink` and no dedicated conflict-resolution command.
- Windows binaries are built and published but not yet tested on a real
  machine.

## Contributing

Issues and pull requests are welcome. Before sending a change:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Releases are built by [`.github/workflows/release.yml`](.github/workflows/release.yml)
when a `v*` tag is pushed.

## License

[MIT](LICENSE)
