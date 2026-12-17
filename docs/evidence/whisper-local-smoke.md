# Local Whisper Medium smoke (manual, owner-assisted)

Date: 2026-12-17. This is a manual engineering smoke of the in-process engine,
not an automated test and not the final owner acceptance run on the Turkish
41.2 s dictation/silence scenarios from
[the idea](../ideas/whisper-medium-local-engine.md). No audio, model file,
transcript text or API key is committed.

## Setup

- Downloaded the pinned `ggml-medium-q8_0.bin` from the Hugging Face URL in
  `crates/warp-scribe-core/src/whisper/model.rs` into a scratch directory
  outside the repository (`/tmp/warp-local-model`), then verified:
  - size `823,369,779` bytes;
  - SHA-256 `42a1ffcbe4167d224232443396968db4d02d4e8e87e213d3ee2e03095dea6502`;
  - accepted by `WhisperProvider::model_ready()` (pinned size + checksum).
- Used whisper.cpp's public 11.0 s English sample WAV for a batch and a paced
  live run through `WhisperProvider` with `engine = whisper`, no API key and
  no network after the model download.
- Host: Linux, 20 logical CPUs, automatic thread budget 16, **debug** test
  profile (`cargo test`); CPU-only inference.

## Observations

- Batch (`BatchOptions` with `language = en`, beam 5): returned
  `model = whisper-medium` and a non-empty transcript matching the sample
  sentence in about 5.0 s including the first model load in the debug build.
- Paced live (100 ms chunks at real-time pace, 0.8 s appended silence): finals
  were committed in order as the silence gate fired, the tail flushed at
  `stop_and_drain`, and a repeated voiced-only stream produced a live preview
  `Partial` before stop. Previews never appeared as committed segments.
- First local connect in a fresh debug process took about 9 s when the model
  checksum had not been warmed and the context was cold; a run that had warmed
  the process-local checksum cache first connected in about 0.4 s (the
  provider's context cache then avoids reloading the weights for later takes).
  Release builds and a warm Settings/doctor status read are expected to be
  much faster; this still needs owner timing on the target machine.
- The debug run's bulk final inference (one 11 s segment at beam 5) ran faster
  than real time in batch; preview/final queue behaviour under a long
  continuous take was not benchmarked in release. The idea's fatal signal
  (queue growth or final latency above roughly twice the note's +7-8 s) is
  therefore still an owner acceptance check, not a settled result.

## Automated coverage that did run

- `cargo test --locked -p warp-scribe-core --lib whisper` — pure gate,
  cadence, silence/speech gate, preview/final split, prompt and context tests.
- `cargo test --locked -p warp-scribe-core --test whisper_model` — local HTTP
  downloader (atomic `.part`, size, checksum, HTTP errors, manual placement).
- `cargo test --locked -p warp-scribe-core --test whisper_provider` — keyless
  local live/batch, retry-only fallback, no cloud retry after local failure,
  standalone `transcribe` for batch and realtime.
- `cargo test --locked -p warp-scribe-core --test whisper_settings` and
  `--test doctor` — settings shape/validation and the local doctor checks.
- Headless settings/onboarding probes cover the UI cards and Finish rules
  with fake `PanelServices`; they never download or load the real model.
