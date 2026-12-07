# Local semantic warnings

Scram can compare a researcher's visible replies across turns and flag a run of similar plans. The warning appears in the dashboard feed and in `inspect`. Admission, settlement, budgets and the exact tool-loop breaker operate independently.

## Prepare once

From the repository root, build the release executable and explicitly prepare its two model files. The default build includes the CPU backend. Preparation uses a POSIX shell, curl and either sha256sum or shasum.

```sh
cargo build --release --locked
model_dir="$HOME/.cache/scram/all-MiniLM-L6-v2-c9745ed"
./scripts/prepare-semantic-model.sh "$model_dir"
```

The script downloads the following assets from `sentence-transformers/all-MiniLM-L6-v2` at revision `c9745ed1d9f207416be6d2e6f8de32d1f16199bf`, then checks both digests before installing them. Existing verified assets from the Python-backed release work directly.

| Local file | Source in pinned revision | SHA-256 |
|---|---|---|
| `model.onnx` | `onnx/model.onnx` | `6fd5d72fe4589f189f8ebc006442dbb529bb7ce38f8082112682524616046452` |
| `tokenizer.json` | `tokenizer.json` | `be50c3628f2bf5bb5e3a7f17b1f74611b2561a3a27eeab05e5aa30f411572037` |

## Run offline

Copy `target/release/scram` and the prepared directory to the destination. For example, from a directory containing `scram` and `model/`:

```sh
./scram semantic-demo --semantic-model ./model --db semantic-demo.db
./scram inspect --db semantic-demo.db --session repeated-plan
```

The demo uses simulated calls and real embeddings. Omit `--db` for a fresh in-memory run. To enable warnings on a running proxy, supply its normal routes file and upstream configuration:

```sh
./scram serve --routes routes.toml --db serve.db --tui --semantic-model ./model
```

Rust Tokenizers and the tract CPU inference engine are linked into Scram. The worker verifies both asset hashes and opens the ONNX graph in process. Encoding includes the tokenizer's special tokens, with padding and truncation disabled. Over 256 tokens skips the observation. The encoder receives an all-ones attention mask and zero token types. Mean pooling uses FP32 across all returned tokens, including special tokens. The history code normalizes in FP64 when computing cosine scores.

Only `--semantic-model DIR` enables inference. Startup never downloads assets. Missing files and digest errors appear as an unavailable detector in inspection and leave the proxy guards operational. Inspection reports the last detector status written to that database, including after shutdown.

To reproduce numerical verification with the real model:

```sh
SCRAM_TEST_MODEL="$model_dir" cargo test --release --locked --bin scram real_model_parity -- --ignored --nocapture
```

The test checks six pairwise cosines against full-precision reference values from the previous ONNX Runtime CPU backend. The absolute tolerance of 0.0001 allows for FP32 execution differences and four-decimal display rounding. The test also checks the 256-token boundary.

## How to read a warning

- **Turn selection.** One observation per successfully settled assistant turn, after complete JSON or the streaming terminal marker. OpenAI uses choice index zero (array position if an index is absent in a JSON response), visible content and refusal text. Anthropic uses text blocks. Tool arguments, reasoning, prompts, failed responses and interrupted fragments never enter inference. Interrupted requests are outside the sequence of completed turns.
- **Ordering and isolation.** A session/node pair has its own history. Settlement commit order determines the sequence, even when an older call finishes last. Each observation points to the preceding committed observation. A lost predecessor resets comparison history. Settlement replay cannot enqueue another turn. Independent proxy processes have separate workers.
- **Similarity.** Compare against the eight most recent eligible turns for that node. The largest cosine at or above `--semantic-threshold` qualifies. Ties favor the most recent match. Two consecutive qualifying turns by default trigger one warning, so at least three turns are needed from a cold start. Set `--semantic-streak` to 1 through 8. A nonmatch resets the streak and rearms warnings, while retaining recent comparisons. A warning stores the best pair for each qualifying turn and the final pair's score.
- **Bounds and gaps.** A dedicated worker accepts up to 32 queued turns and keeps up to 128 session/node histories. Empty or tool-only turns, a provider truncation marker, over 4,096 UTF-8 bytes or over 256 model tokens (including special tokens) discard the whole observation and reset that node's evidence. Queue overflow also breaks the affected node's chain. Inspection shows skip counts by reason. Evicted histories start cold.
- **Recovery and privacy.** Warning metadata and skip counts persist in SQLite. Text and vectors live only in memory. Restart loses queued work and comparison history. Inspection retains warnings after they age out of the 64-event dashboard feed.

The repeated-plan demo produced best prior scores of 0.8964 and 0.7329. The genuine-progress demo produced 0.5570 and 0.5865. The default 0.70 separates those two examples. These six English sentences are a calibration example. Shared vocabulary, a changed finding, and a valid restatement can all score highly. A warning invites a developer to review the named turns.
