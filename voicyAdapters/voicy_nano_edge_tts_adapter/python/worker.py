#!/usr/bin/env python3
import sys
import os
import json
import gc
import traceback
import numpy as np

def log(*args, **kwargs):
    print(*args, file=sys.stderr, **kwargs)
    sys.stderr.flush()

def send_frame(tag, payload):
    sys.stdout.buffer.write(tag)
    sys.stdout.buffer.write(len(payload).to_bytes(4, byteorder='little'))
    sys.stdout.buffer.write(payload)
    sys.stdout.buffer.flush()

def main():
    loaded_tts = None
    sample_rate = 24000
    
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
            log(f"Invalid JSON: {line}, err: {e}")
            continue
        
        cmd = req.get("cmd")
        if cmd == "ping":
            send_frame(b"J", json.dumps({"ok": True}).encode("utf-8"))
            continue
        
        elif cmd == "load":
            model_dir = req.get("model_dir", "")
            backend = req.get("backend", "onnx")
            voice = req.get("voice", "af_heart")
            try:
                if model_dir and model_dir not in sys.path:
                    sys.path.insert(0, model_dir)
                
                if backend == "onnx":
                    import onnx_tts
                    loaded_tts = onnx_tts.NanoEdgeTTS(model_dir=model_dir, voice=voice)
                elif backend == "pytorch":
                    import nano_tts
                    loaded_tts = nano_tts.load(model_dir=model_dir)
                else:
                    raise ValueError(f"Unknown backend: {backend}")
                
                resp = {"ok": True, "sample_rate": sample_rate, "voices": [voice]}
                send_frame(b"J", json.dumps(resp).encode("utf-8"))
            except Exception as e:
                log(f"Load error: {traceback.format_exc()}")
                loaded_tts = None
                resp = {"ok": False, "error": str(e)}
                send_frame(b"J", json.dumps(resp).encode("utf-8"))
            continue
        
        elif cmd == "unload":
            loaded_tts = None
            gc.collect()
            send_frame(b"J", json.dumps({"ok": True}).encode("utf-8"))
            continue
        
        elif cmd == "synth":
            req_id = req.get("req_id", 0)
            text = req.get("text", "")
            voice = req.get("voice", "af_heart")
            speed = req.get("speed", 1.0)
            
            try:
                if loaded_tts is None:
                    raise RuntimeError("Model not loaded")
                
                if hasattr(loaded_tts, "stream"):
                    for chunk in loaded_tts.stream(text, voice=voice, speed=speed):
                        if isinstance(chunk, bytes):
                            send_frame(b"A", chunk)
                        else:
                            send_frame(b"A", chunk.astype(np.float32).tobytes())
                    end_resp = {"ok": True, "sample_rate": sample_rate}
                    send_frame(b"E", json.dumps(end_resp).encode("utf-8"))
                elif hasattr(loaded_tts, "synthesize"):
                    audio = loaded_tts.synthesize(text, voice=voice, speed=speed)
                    if not isinstance(audio, bytes):
                        audio = audio.astype(np.float32).tobytes()
                    
                    chunk_size = 16384 # 4096 float32s
                    for i in range(0, len(audio), chunk_size):
                        send_frame(b"A", audio[i:i+chunk_size])
                    
                    end_resp = {"ok": True, "sample_rate": sample_rate}
                    send_frame(b"E", json.dumps(end_resp).encode("utf-8"))
                else:
                    raise RuntimeError("Loaded TTS instance has no stream or synthesize method")
            except Exception as e:
                log(f"Synth error: {traceback.format_exc()}")
                end_resp = {"ok": False, "error": str(e)}
                send_frame(b"E", json.dumps(end_resp).encode("utf-8"))
            continue

if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        pass
