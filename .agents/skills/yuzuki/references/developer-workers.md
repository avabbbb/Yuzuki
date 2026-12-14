# Developer worker path (debugging only, measured 2026-10)

The Operation Registry exposes media.import_folder, media.list, asr.run, translate.run, tts.synthesize, spatial.analyze, spatial.render and mix.export. Each queues the Desktop's existing job; follow it with job list. So import, transcription, translation, TTS, spatial rendering and mix export all go through the CLI (yuzuki translate run, yuzuki tts synthesize, yuzuki spatial analyze/render, yuzuki mix export) or MCP. Provider/secret and voice profile configuration are still GUI-only. The developer run below drives the workers directly and is only for debugging a worker; never use it to write the Desktop database.

1. Decode: ffmpeg to 16 kHz mono PCM16 WAV (ASR input) and stereo WAV at source rate (spatial reference).
2. ASR: pipe one JSON request (`model_id`, `language`, `device`, `media_path`) to workers/asr/faster_whisper_worker.py on stdin; set YUZUKI_ASR_MODEL_DIR. Measured on RTX 3050 Ti 4 GB, 18:41 audio, large-v3-turbo int8_float16: about 58 s, VRAM peak about 3.2 GB. Use device=cuda explicitly; it fails instead of silently falling back to cpu.
3. Spatial analyze: send one protocol v1 `audio.spatialize` request with `input.op: analyze` to `python -m spatial.worker` from workers/dubber; stdin EOF drains and exits. Measured about 30 s for the same file.
4. Translate: only through a configured Desktop provider. A gateway answering 401 means no key is configured; ask the user to set it in Provider settings and never borrow another app's credential.
5. TTS: workers/tts/edge_tts_shim.py serves OpenAI `/v1/audio/speech` on loopback and needs HTTPS_PROXY for edge-tts. Requires edge-tts 7.3.1 or newer (older versions get handshake 403).
6. Spatial render per sentence (`input.op: render`), then mix.

All text sent to a remote LLM or TTS passes the redactor first (app/src-tauri/src/redact.rs; workers/tts/outbound_redact.py for the shim). Never put user directories, keys or tokens into logs, docs or screenshots.

## Measured notes (2026-10-25/26, two full runs, ~18.7 min ASMR source)

- ASR: faster_whisper_worker.py reads one JSON on stdin: contract_version 1, media_path (16 kHz mono WAV), model_id large-v3-turbo, language ja, device cuda. Run 1: 260 lines, 57.5 s, VRAM peak 3218 MiB. Run 2: 264 lines, 338.4 s, peak 3389 MiB (slowdown unexplained, see I-12; try HF_HUB_OFFLINE=1).
- Translate: gateway OpenAI chat, batches of 20, every ja line through for_cloud, budget 4.5 zh chars per second of slot. 260/260 in 342.8 s and 264/264 in 290.0 s, 0 retries, 0 over budget.
- Spatial analyze: analyze_file(source_stereo.wav), about 27-30 s. SpatialTrack.save(path) writes exactly that path, so pass spatial/spatial_track.npz (a bare name works for load but breaks globbing scripts).
- TTS: edge-tts 7.3.1, voice zh-CN-XiaoyiNeural, 2 concurrent requests, up to 5 retries with backoff (sporadic 502 from proxy connect timeouts, I-11). If a clip exceeds its slot by more than 5 %, re-synthesise once with speed = min(1.5, speed x dur/slot + 0.05). About 630-680 s for 260 lines; about half get sped up.
- The shim must patch WAV sizes (fix_wav_sizes): ffmpeg on a pipe leaves RIFF/data at 0xFFFFFFFF and every duration reads as about 89478 s (I-09).
- Before starting the shim, kill any listener on its port with taskkill /F /T: on Windows terminate() only ends the launcher and the old child keeps serving stale code (I-10). Confirm the stdout line "edge-tts shim listening ... proxy=set".
- Trim leading/trailing silence before placing clips (edge-tts adds about 0.17 s lead and 0.96 s tail); after trimming 259/260 and 261/264 fit their slots.
- Render + mix: workers/dubber/dev_render_mix.py RUN_DIR REPO source_trajectory. Clips resampled to 44.1 kHz, rendered at their start_ms, original ducked 9 dB under the dub, dub level matched to the original RMS over dub-active samples, sample peak ceiling 0.85. About 225 s including AAC mux. Result: about -25 LUFS, true peak -1.0 to -1.1 dBTP, per-line ILD correlation with the original 0.973, no renderer fallbacks.
- Export: mp4 with video copied, track 1 = zh dub over ducked ja (default, language chi), track 2 = untouched ja original (jpn).
- Human listening has not been done for these runs; only loudness and ILD checks.
