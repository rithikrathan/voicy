#!/usr/bin/env python3
import sys
import json
import struct
import gc
import traceback

def send_frame(tag: bytes, payload: bytes):
    sys.stdout.buffer.write(tag + struct.pack(">I", len(payload)) + payload)
    sys.stdout.buffer.flush()

def send_json(tag: bytes, obj: dict):
    send_frame(tag, json.dumps(obj).encode("utf-8"))

def main():
    kokoro_instance = None
    sample_rate = 24000

    sys.stderr.write("kokoro_worker started\n")
    sys.stderr.flush()

    while True:
        line = sys.stdin.readline()
        if not line:
            break
        line = line.strip()
        if not line:
            continue

        try:
            req = json.loads(line)
        except Exception as e:
            send_json(b"J", {"ok": False, "error": f"Invalid JSON: {e}"})
            continue

        cmd = req.get("cmd")
        if cmd == "ping":
            send_json(b"J", {"ok": True})
        elif cmd == "load":
            backend = req.get("backend", "onnx")
            model_path = req.get("model_path")
            voices_path = req.get("voices_path")
            voice = req.get("voice", "af_heart")
            lang = req.get("lang", "en-us")
            sample_rate = int(req.get("sample_rate", 24000))

            try:
                if backend == "onnx":
                    from kokoro_onnx import Kokoro
                    if not model_path or not voices_path:
                        raise ValueError("model_path and voices_path required for onnx backend")
                    kokoro_instance = Kokoro(model_path, voices_path)
                    voices = list(kokoro_instance.get_voices()) if hasattr(kokoro_instance, "get_voices") else [voice]
                else:
                    from kokoro import KPipeline
                    lang_code = lang[:1] if lang else 'en'
                    kokoro_instance = KPipeline(lang_code=lang_code)
                    voices = [voice]

                send_json(b"J", {"ok": True, "sample_rate": sample_rate, "voices": voices})
            except Exception as e:
                tb = traceback.format_exc()
                sys.stderr.write(f"Load error: {tb}\n")
                sys.stderr.flush()
                send_json(b"J", {"ok": False, "error": str(e)})

        elif cmd == "synth":
            req_id = req.get("req_id", 0)
            text = req.get("text", "")
            voice = req.get("voice", "af_heart")
            speed = float(req.get("speed", 1.0))
            lang = req.get("lang", "en-us")

            if not kokoro_instance:
                send_json(b"E", {"ok": False, "error": "Model not loaded"})
                continue

            try:
                # Simple sentence splitting or direct generation
                import re
                sentences = [s.strip() for s in re.split(r'(?<=[.!?])\s+', text) if s.strip()]
                if not sentences:
                    sentences = [text]

                # Check if backend is onnx or pytorch
                is_onnx = hasattr(kokoro_instance, "create")

                for sent in sentences:
                    if is_onnx:
                        # kokoro-onnx create yields or returns audio, sample_rate
                        # Depending on kokoro-onnx version, create(text, voice, speed, lang)
                        audio, sr = kokoro_instance.create(sent, voice=voice, speed=speed, lang=lang)
                        if sr:
                            sample_rate = sr
                        # audio is numpy float32 array
                        import numpy as np
                        if isinstance(audio, np.ndarray):
                            pcm_bytes = audio.astype(np.float32).tobytes()
                        else:
                            pcm_bytes = bytes(audio)
                    else:
                        # KPipeline yields generator of (graphemes, phonemes, audio)
                        generator = kokoro_instance(sent, voice=voice, speed=speed, split_pattern=r'\n+')
                        import numpy as np
                        audio_chunks = []
                        for _, _, audio in generator:
                            if isinstance(audio, np.ndarray):
                                audio_chunks.append(audio.astype(np.float32).tobytes())
                            elif audio is not None:
                                audio_chunks.append(bytes(audio))
                        pcm_bytes = b"".join(audio_chunks)

                    # Send chunks in <= 16384 bytes
                    chunk_size = 16384
                    for i in range(0, len(pcm_bytes), chunk_size):
                        chunk = pcm_bytes[i:i+chunk_size]
                        if chunk:
                            send_frame(b"A", chunk)

                send_json(b"E", {"ok": True, "sample_rate": sample_rate})
            except Exception as e:
                tb = traceback.format_exc()
                sys.stderr.write(f"Synth error: {tb}\n")
                sys.stderr.flush()
                send_json(b"E", {"ok": False, "error": str(e)})

        elif cmd == "unload":
            kokoro_instance = None
            gc.collect()
            send_json(b"J", {"ok": True})
        else:
            send_json(b"J", {"ok": False, "error": f"Unknown command: {cmd}"})

if __name__ == "__main__":
    try:
        main()
    except Exception as e:
        sys.stderr.write(f"Fatal worker error: {e}\n")
        sys.stderr.flush()
        sys.exit(1)
