# Models, weights and licenses

This project ships **no model weights**. Neither the git repository nor the installers
contain any: weights are downloaded on demand from their publishers (Manager → Models)
into the user's own data directory, and the app verifies every **downloaded** file
against a pinned `sha256` before installing it.

That separation matters for licensing: **[LICENSE](LICENSE) (Apache-2.0) covers the
application code only.** Each set of weights stays under the license its publisher gave
it, and this file is the human-readable list of those licenses. The machine-readable
source of truth is the model catalog in
[`crates/local-ai/src/models/catalog.rs`](crates/local-ai/src/models/catalog.rs)
(`license` field of every entry), and the same license string is shown in the app's
model manager.
## Three separate layers

| Layer | Whose terms apply | Where it is stated |
|---|---|---|
| Application code | Apache-2.0, this project | [LICENSE](LICENSE) |
| Model weights | the model's publisher | this file + the publisher's model card |
| Audio / MIDI you generate | you — subject to the model's terms and to the rights you hold in the input | "Outputs" below |

Do not describe the whole product as "Apache-2.0 including its models": the code is
Apache-2.0, the weights are not ours to relicense.

## Bundled models

These small weights are shipped inside the app so the feature works on first launch.
They are permissively licensed and redistributed unmodified.

| Model | Feature | License | Publisher / source |
|---|---|---|---|
| Basic Pitch (`basic-pitch-nmp.onnx`) | audio → MIDI | Apache-2.0 | Spotify; ONNX export mirrored on Hugging Face (`AEmotionStudio/basic-pitch-onnx-models`) |
| LocalVQE (`localvqe-ns.onnx`) | vocal denoise / dereverb | Apache-2.0 | LocalAI-io; ONNX export produced by this project's `tools/export-localvqe-onnx.py` and mirrored on Hugging Face (`ailm32442/localvqe-ns-onnx`) |
| Beat This! log-mel frontend (`mel_spectrogram.onnx`) | tempo detection (front half) | MIT | danigb/beat-this-rs |

## On-demand models

Downloaded by the user, stored outside the source tree, never redistributed by this
project. Permissive licenses first; the non-commercial ones are called out separately.

| Model id | Feature | License | Publisher / source |
|---|---|---|---|
| `beat-this` | tempo detection | MIT | Beat This! (JKU Linz, ISMIR 2024); FP32 `final0` weights from `danigb/beat-this-rs` |
| `htdemucs-ort-v1` | stem separation (4 stems) | MIT | Meta Demucs v4 (`htdemucs`); ORT export mirrored on Hugging Face / ModelScope |
| `htdemucs-6s` | stem separation (6 stems) | MIT | Meta Demucs v4 (`htdemucs_6s`); self-contained ONNX export |
| `soulx-singer-fp16` / `soulx-singer-fp32` | singing voice | Apache-2.0 | SoulX-Singer (Soul AI Lab); ONNX split export on ModelScope, byte-identical Hugging Face mirror |
| `soulx-svc-fp16hq` / `soulx-svc-fp32` | voice swap (SVC) | Apache-2.0 | SoulX-Singer-SVC (Soul AI Lab); ONNX split export on ModelScope |
| `ace-step-turbo-q8` / `ace-step-turbo-bf16` | song generation (fast, 8-step turbo) | MIT | ACE-Step; GGUF weights from `audio-cpp/audio.cpp-gguf` (Hugging Face + ModelScope) |
| `ace-step-base-bf16` / `ace-step-base-q8` | song generation (quality, 32–64-step base) | MIT | ACE-Step; GGUF weights from `audio-cpp/audio.cpp-gguf` (Hugging Face + ModelScope) |
| `heartmula-q8-0` / `heartmula-f16` | song generation (lyrics + comma style tags, infinite mode) | Apache-2.0 | HeartMuLa-oss-3B; GGUF weights from `audio-cpp/audio.cpp-gguf` |
| `minimax-music3-q4-0` / `-q8-0` / `-bf16` | song generation (caption + lyrics, multi-component package) | MiniMax model licence (not OSI) | MiniMax Music 3; GGUF package from `audio-cpp/MiniMax-Music3-GGUF` |
| `stable-audio-3-small-music-*` / `-small-sfx-*` / `-medium-*` | text → music / SFX, init-audio & inpainting | **Stability Community Licence** (not OSI; commercial use needs a separate grant) | Stable Audio 3; GGUF weights from `audio-cpp/audio.cpp-gguf` |
| `magenta-rt2-small-*` / `magenta-rt2-base-*` | text-style (or reference-audio) → 48 kHz instrumental | CC BY 4.0 | Magenta RealTime 2 (Google DeepMind); GGUF from `audio-cpp/Magenta-RealTime-2-GGUF` |
| `mulacover-q8-0` / `mulacover-f16` | cover song from reference audio **or** melody + chord MIDI | **Upstream non-commercial** (MuLaCover MODEL_LICENSE) | MuLaCover (HeartMuLa); GGUF from `audio-cpp/audio.cpp-gguf` |
| `qwen3-asr-1.7b` / `qwen3-asr-0.6b` | lyrics transcription (ASR) | Apache-2.0 | Qwen3-ASR (Alibaba); GGUF weights from `audio-cpp/audio.cpp-gguf` |
| `crisperwhisper-2-large` | lyrics transcription (ASR) | MIT | CrisperWhisper 2.0; GGUF weights from `audio-cpp/audio.cpp-gguf` |
| `muscriptor-small` / `-medium` / `-large` | audio → MIDI (multi-instrument) | **CC BY-NC 4.0** | Mirelo × Kyutai; GGUF conversions from `audio-cpp/audio.cpp-gguf` (Hugging Face + ModelScope), run by the `audiocpp` engine |

## Non-commercial models (CC BY-NC 4.0)

Three families are licensed **Creative Commons Attribution-NonCommercial 4.0
International** — [CC BY-NC 4.0](https://creativecommons.org/licenses/by-nc/4.0/).
MuLaCover is a fourth: its upstream `MODEL_LICENSE` also restricts the weights and
generated outputs to non-commercial use, without being CC BY-NC.
They are optional, are not bundled, and are downloaded only when a user asks for them.
**You may not use these weights for commercial purposes**, and this project cannot grant
you such a right.

### YuE2 (song generation)

- Weights: `yue2-q8-0`, `yue2-q4-0`, `yue2-bf16` — released by **Multimodal Art
  Projection (M·A·P)** under CC BY-NC 4.0.
- Upstream **code** (inference tooling, the `audiocpp` engine) is Apache-2.0; only the
  weights are non-commercial. The engine itself is downloaded separately and is not
  bundled either.
- Sources: Hugging Face and ModelScope, repository `audio-cpp/Yue2-3B-GGUF`.
- Attribution to M·A·P and the HKUST collaborators is required for derived works.
- The weights may not be sublicensed, resold or used behind a paid service.
- **Outputs** follow the upstream terms: creators keep and may commercialize the tracks
  they generate (streaming, games, video, etc.), subject to ordinary copyright and
  Content-ID risk. Output rights do **not** make the weights commercial.

### SheetSage2 (cover / audio → score)

- Weights: `sheetsage2-orig` — CC BY-NC 4.0, published by the SheetSage2 authors.
- Sources: Hugging Face and ModelScope, repository `audio-cpp/SheetSage2-GGUF`.

### MuScriptor (multi-instrument audio → MIDI)

- Weights: `muscriptor-small`, `muscriptor-medium`, `muscriptor-large` — released by
  **Mirelo × Kyutai** under CC BY-NC 4.0 (the upstream repository is gated and asks for
  research use; user must hold the rights to the input audio).
- Sources: the GGUF conversions published by the audio.cpp project on Hugging Face and
  ModelScope, repository `audio-cpp/audio.cpp-gguf`, directory `MuScriptor-Small-GGUF/`
  (all three sizes live in that one directory).
- Run by the optional `audiocpp` engine (`--task midi --family muscriptor`), which is
  Apache-2.0; only the weights are non-commercial.
- Outputs: the MIDI notes landed in your project are yours, subject to the same
  input-rights requirement.
- Same restriction: non-commercial use of the weights only.

## Outputs

- MIDI, audio and score files you create with the app are yours. The model licenses do
  not restrict what you do with your own output, as long as you had the rights to the
  input audio.
- For music generation models the upstream publishers allow commercializing generated
  tracks (see YuE2 above), but no model can guarantee that an output does not resemble
  an existing work — that risk stays with you.
- Transcribing or covering a recording you do not have rights to is not permitted by any
  of these model licenses, whatever the local code does.

## Redistributing or building commercially

- The source repository and the official installers contain the code and the bundled
  permissive models only; if you fork and redistribute, keep it that way.
- Do not add the on-demand weights to your own repository, installer or Docker image.
  CC BY-NC weights cannot be redistributed as part of a commercial product.
- If you want a commercial build that includes the NC features, obtain a commercial
  license from the weight publisher (M·A·P for YuE2, the SheetSage2 authors), or ship
  the app without those models.
- Attribution: `NOTICE` lists the third-party code and assets this project redistributes;
  this file lists the weights it does not.

## Verifying the list

- Every entry in the catalog carries its SPDX-ish license string; the model manager shows
  it next to the size and the download source.
- Every downloaded file is checked against the `sha256` pinned in the catalog, so a
  mirrored or proxied download cannot silently replace the bytes.
- Every download URL is pinned to a **commit**, never to `master` / `main`. A mutable
  branch would let an upstream re-upload turn our own hash check into a download failure
  ("100% then sha256 mismatch"), with no fallback source to save it. Two tools keep that
  honest:

  | Command | What it does |
  |---|---|
  | `node tools/pin-models.mjs` | reports any URL that still follows a floating branch (fails) |
  | `node tools/pin-models.mjs --write` | pins those URLs to the branch head commit |
  | `node tools/pin-models.mjs --bump` | moves already-pinned URLs to the current head — a deliberate model upgrade, expect hashes to change |
  | `node tools/check-models.mjs --deep` | fetches every pinned URL and compares the live `sha256` with the catalog (`--deep` also downloads small files that expose no hash header; `--strict` fails on anything unverified) |
  | `node tools/check-models.mjs --proxy socks5h://127.0.0.1:7892` | same, through a proxy — Node's `fetch` ignores the OS proxy, so this is how you verify against the real HF instead of the mirror (`MODEL_PROXY=` works too) |

  `pin-models.mjs` only fixes the *revision*; `check-models.mjs` is what proves the bytes
  behind that revision are still the ones we validated. Run both after touching the
  catalog. `HF_MIRROR=https://…` overrides the mirror used to reach Hugging Face (the
  mirror is a transport only; revisions come from the repository itself).
- If a license here and a publisher's model card ever disagree, the publisher's model card
  wins — please open an issue so we can correct this file.

