# Feature 17: RAG Knowledge Tiering (L1 resident idioms + L2 source-tier weighting)

> Decision: see [[decisions/18_rag-tier-encoding]] — alternatives evaluated, not pursued.

## Purpose

Two complementary levels of knowledge governance over the existing RAG/system-prompt stack:

- **L1 (resident positive anchor):** a compact eps-idiom cheat-sheet that ALWAYS sits in the
  system prompt, search-independent, so the model never falls back to SCMDraft classic
  triggers or hallucinates eps syntax when retrieval misses. Today `[epscript]` only carries
  the *prohibition* ("never write classic triggers"); the *positive* "write eps like this"
  anchor is missing and left to RAG.
- **L2 (source-trust weighting):** the corpus is ~87% unverified (incl. 1000 Q&A-post chunks
  that may contain wrong/unsolved code), yet `rank()` uses cosine alone, so a wrong Q&A post
  can outrank the official manual. Attach a per-chunk source tier and fold it into ranking.

The existing priority order is unchanged: **[first principles] (L0) > L1 idioms > [reference
context] (L2)**. L0 always outranks everything.

## L1 — resident eps idioms

A new constant `EPS_IDIOMS` (target 800–1500 tokens, "full" budget) added to
`src-tauri/src/engine.rs`, emitted by `build_system_prompt` and `resume_turn_text` AFTER the
`[first principles]` section and BEFORE `[reference context]`. It is positive, example-bearing
eps patterns for the 10–12 most-miscoded constructs:

- entry functions (`onPluginStart` / `before`/`afterTriggerExec`), no PreserveTrigger
- `$U(unit)` / `$L(location)` constant mapping
- death-counter read/set idiom (and the L0 rule: back counters with never-dying unit ids)
- `CreateUnit` / `Bring` with inverted locations
- EPD read with masking (`MemoryXEPD(epd + 0x64/4, …, 0xFFFF)`)
- `setcurpl`/`getcurpl` restore idiom
- loop with a guaranteed break (never `while(true)`)
- production-token button skill (edit the unit's OWN button set in place)

This is distinct from the crash-avoidance idioms already at the tail of `first_principles.md`:
L1 = "the correct eps way to do X", L0 = "never do Y". Where they overlap, L1 cross-references
the L0 item number rather than restating the prohibition.

## L2 — v2 index format, tiers, and weighted ranking

The index stores a tier from 0 to 3 for each entry.

### v2 binary format (entry layout)

```
header:  magic "ERAG" | version u32 = 2 | count u32
entry:   id u64 | vector f32 x EMBED_DIM(1024) | tier_level u8 | text(len u32 + bytes) | source(len u32 + bytes)
```

The format is defined in BOTH the index builder (write) and `src-tauri/src/rag.rs`
(write+load) — keep them byte-identical; a differential serialization test guards parity.
v1 (no `tier_level`) is rejected by the runtime loader once v2 ships; migration produces v2.

### Weighted ranking

`rank()` becomes `score = cosine(query, entry) × TIER_WEIGHT[entry.tier_level]`, where
`TIER_WEIGHT` is a 4-element code constant chosen so tier nudges, never dominates, the cosine
signal (bge-m3 cosines cluster ~0.3–0.9; weights live in a narrow band near 1.0, e.g.
`[1.00, 1.05, 1.10, 1.15]` — exact values tuned by measurement and pinned with a test). Tie-break
stays lower-`id`. Top-k clamp (`MAX_TOP_K = 10`) unchanged.

```mermaid
flowchart LR
    Q[query vec] --> C[cosine vs each entry]
    C --> W["x TIER_WEIGHT[tier_level]"]
    W --> S[sort desc, tie=lower id]
    S --> K[take top-k]
```

## Bootstrap

The runtime discovers the highest stable index release and checks binary compatibility.

## GPU differential-test track (separate, gated)

GPU ONNX embedding is investigated ONLY to speed FUTURE re-embeds; it is NOT on the L1/L2
critical path and NOT wired into CI (the `ubuntu-latest` runner has no GPU).

- A local-only differential test embeds a fixed corpus subset on CPU EP and (if available) on
  GPU/CUDA EP, recording pairwise cosine into a fixture.
- Acceptance gate: GPU-built vectors are adoptable for a CPU-query runtime ONLY if pairwise
  cosine is effectively 1.0 (e.g. > 0.9999). The runtime query is CPU-embedded, so any space
  mismatch degrades search. If the gate fails, the documented conclusion is "GPU build not
  adopted; CPU build remains canonical."
- `Bgem3InitOptions` does not currently expose EP selection; enabling CUDA requires the ort
  `cuda` feature on the `ci` builder. This investigation must not alter the canonical CPU path.

## Implementation

- `src-tauri/src/engine.rs` — `EPS_IDIOMS` constant + placement in `build_system_prompt` / `resume_turn_text`
- `src-tauri/src/rag.rs` — `IndexEntry.tier_level`, v2 write/load (MAGIC unchanged, VERSION=2), `TIER_WEIGHT`, weighted `rank()`
- `src-tauri/src/bootstrap.rs` — persisted index loader still requires binary layout v2; release
  generation v4 forces installed v3 corpus assets to refresh through the manifest/sha256 path
- external: `fastembed 5.15` (BGEM3Q), `sha2` (manifest digest)
- [BOUND 2026-06-12 from EUD-159-22ba; advanced to release generation v4] `src-tauri/src/setup.rs` — `run_bootstrap_inner` re-fetches the release manifest when the pinned `rag_index.version` differs from `REQUIRED_RAG_INDEX_VERSION`, so stale v1/v2/v3 installations upgrade to v4
