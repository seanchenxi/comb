# Copilot local memory store — format notes

**Status: provisional.** The format of `.github/copilot-memories.jsonl`
(VS Code setting `chat.copilot.memory.local.enabled`) is **not publicly
documented**. comb's support for it is built on a guess.

## The fixture is a placeholder

`tests/fixtures/copilot-memories.jsonl` is **synthetic**: it was written by
hand, not captured from Copilot. Each line looks like:

```json
{"id":"m-001","content":"Use pnpm, not npm.","createdAt":"2026-12-01T10:00:00Z"}
```

Nothing guarantees that Copilot uses these key names.

## How comb detects the schema

comb does not hard-code key names. It reads the file and infers them
(`copilot::detect`):

- Blank lines are ignored. Every other line must be a JSON object; otherwise
  the store is not used (`Fallback` mode, with a reason that `comb doctor`
  shows).
- **Text key**: the first of `content`, `text`, `fact`, `memory` whose value
  is a string on *every* line. None found → `Fallback`.
- **Id key** (optional): the first of `id`, `uuid` present (string or number)
  on every line.
- A missing, unreadable, non-UTF-8 or empty file → `Fallback`.

Each line becomes an entry with slug `copilot-<id>` (when the id gives a
valid slug), else `copilot-` + the first 8 hex digits of the SHA-256 of the
line. Lines carrying a `comb_slug` key were written by comb and are collected
back under that slug, with `comb_source` as their source.

## Writing into the store is off

By default comb **never modifies** the JSONL: it only reads it. Entries
missing from it (Claude memories, Copilot memories from other machines) are
rendered into `.github/instructions/comb-memory.instructions.md` instead.

Writing comb lines into the store is enabled with `copilot_write_store: true`
in `config.yaml`. Keep it `false` until it is confirmed that Copilot still
reads a file whose lines carry the extra keys `comb_slug` and `comb_source`.

## Verifying the format

Help is welcome to replace the synthetic fixture with a real capture:

1. In VS Code, enable `chat.copilot.memory.local.enabled`.
2. In a throwaway git repo, ask Copilot to remember two facts.
3. Copy `.github/copilot-memories.jsonl` over
   `tests/fixtures/copilot-memories.jsonl`, then run
   `cargo test --test agent_copilot` (adjust `TEXT_KEYS` / `ID_KEYS` in
   `src/agents/copilot.rs` and the tests if the real keys differ).
4. Record the real keys and their meaning in this document.
5. Add a line by hand with an extra `"comb_slug":"test","comb_source":"x"`
   key, reload VS Code and check that Copilot still lists every memory and
   does not rewrite or drop that line. Only then is it safe to turn on
   `copilot_write_store`.
