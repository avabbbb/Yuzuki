#!/usr/bin/env python3
"""One-shot offline Matcha TTS worker (sherpa-onnx, CPU).

LOCAL VOICE: nothing leaves the device. Model: Matcha-TTS icefall zh-baker
(one Chinese female speaker) with the Vocos 22.05 kHz vocoder.

model_dir holds model-steps-3.onnx, lexicon.txt, tokens.txt,
phone.fst, date.fst, number.fst and vocos-22khz-univ.onnx.

Reads ONE JSON object on stdin:
    {"contract_version": 1, "text": str, "speed": 0.5..2.0,
     "model_dir": absolute path, "output_path": absolute path}
Writes 16-bit PCM WAV to output_path and prints ONE JSON line on stdout:
    {"ok": true, "format": "wav", "bytes": n, "sample_rate": 22050}
or, with exit code 1:
    {"ok": false, "error": {"code": "invalid_input"|"synthesis_failed",
                             "message": str, "retryable": false}}
"""

from __future__ import annotations

import json
import os
import sys
import wave

CONTRACT_VERSION = 1
# sherpa-onnx >= 1.12.15 needs no dict_dir for this model.
MODEL_FILES = ('model-steps-3.onnx', 'lexicon.txt', 'tokens.txt', 'vocos-22khz-univ.onnx')


class WorkerError(Exception):
    def __init__(self, code: str, message: str):
        super().__init__(message)
        self.code = code
        self.message = message


def parse_request(raw: bytes) -> dict:
    try:
        req = json.loads(raw.decode('utf-8-sig'))
    except (UnicodeDecodeError, json.JSONDecodeError) as e:
        raise WorkerError('invalid_input', f'request is not JSON: {e}')
    if not isinstance(req, dict):
        raise WorkerError('invalid_input', 'request must be a JSON object')
    if req.get('contract_version') != CONTRACT_VERSION:
        raise WorkerError('invalid_input', f'unsupported contract_version {req.get("contract_version")!r}')
    text = str(req.get('text') or '').strip()
    if not text:
        raise WorkerError('invalid_input', 'text is empty')
    try:
        speed = min(2.0, max(0.5, float(req.get('speed') or 1.0)))
    except (TypeError, ValueError):
        speed = 1.0
    model_dir = str(req.get('model_dir') or '')
    missing = [name for name in MODEL_FILES if not os.path.exists(os.path.join(model_dir, name))]
    if missing:
        raise WorkerError('invalid_input', f'model_dir {model_dir!r} lacks {", ".join(missing)}')
    output_path = str(req.get('output_path') or '')
    if not os.path.isabs(output_path):
        raise WorkerError('invalid_input', 'output_path must be absolute')
    return {'text': text, 'speed': speed, 'model_dir': model_dir, 'output_path': output_path}


def synthesize(req: dict) -> dict:
    import sherpa_onnx as so

    d = req['model_dir']
    rules = ','.join(
        os.path.join(d, name) for name in ('phone.fst', 'date.fst', 'number.fst') if os.path.exists(os.path.join(d, name))
    )
    config = so.OfflineTtsConfig(
        model=so.OfflineTtsModelConfig(
            matcha=so.OfflineTtsMatchaModelConfig(
                acoustic_model=os.path.join(d, 'model-steps-3.onnx'),
                vocoder=os.path.join(d, 'vocos-22khz-univ.onnx'),
                lexicon=os.path.join(d, 'lexicon.txt'),
                tokens=os.path.join(d, 'tokens.txt'),
            ),
            num_threads=max(1, min(4, os.cpu_count() or 1)),
        ),
        rule_fsts=rules,
        max_num_sentences=1,
    )
    if not config.validate():
        raise WorkerError('synthesis_failed', 'sherpa-onnx rejected the Matcha model config')
    audio = so.OfflineTts(config).generate(req['text'], sid=0, speed=req['speed'])
    samples = list(audio.samples)
    if not samples:
        raise WorkerError('synthesis_failed', 'Matcha produced no audio')
    pcm = bytearray()
    for value in samples:
        pcm += int(max(-1.0, min(1.0, value)) * 32767).to_bytes(2, 'little', signed=True)
    part = req['output_path'] + '.part'
    with wave.open(part, 'wb') as out:
        out.setnchannels(1)
        out.setsampwidth(2)
        out.setframerate(audio.sample_rate)
        out.writeframes(bytes(pcm))
    os.replace(part, req['output_path'])
    return {'ok': True, 'format': 'wav', 'bytes': os.path.getsize(req['output_path']), 'sample_rate': audio.sample_rate}


def emit(payload: dict) -> None:
    sys.stdout.buffer.write((json.dumps(payload, ensure_ascii=False) + '\n').encode('utf-8'))
    sys.stdout.buffer.flush()


def main() -> int:
    try:
        emit(synthesize(parse_request(sys.stdin.buffer.read())))
        return 0
    except WorkerError as e:
        error = {'code': e.code, 'message': e.message, 'retryable': False}
    except Exception as e:  # noqa: BLE001 - the Desktop needs one JSON line either way
        error = {'code': 'synthesis_failed', 'message': f'{type(e).__name__}: {e}', 'retryable': False}
    emit({'ok': False, 'error': error})
    return 1


if __name__ == '__main__':
    sys.exit(main())
