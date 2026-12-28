#!/usr/bin/env python3
import sys
import json
import struct
import traceback
import gc

tts = None
sample_rate = 24000

def log_err(msg):
    sys.stderr.write(f"[supertonic_worker] {msg}\n")
    sys.stderr.flush()

def send_frame(tag, payload):
    sys.stdout.buffer.write(tag)
    sys.stdout.buffer.write(struct.pack('<I', len(payload)))
    sys.stdout.buffer.write(payload)
    sys.stdout.buffer.flush()

def send_json(obj, tag=b'J'):
    send_frame(tag, json.dumps(obj).encode('utf-8'))

def send_audio(pcm_bytes):
    # chunk <= 16384 bytes
    chunk_size = 16384
    for i in range(0, len(pcm_bytes), chunk_size):
        chunk = pcm_bytes[i:i+chunk_size]
        sys.stdout.buffer.write(b'A')
        sys.stdout.buffer.write(struct.pack('<I', len(chunk)))
        sys.stdout.buffer.write(chunk)
    sys.stdout.buffer.flush()

def split_sentences(text):
    # Simple sentence splitting on punctuation
    import re
    parts = re.split(r'(?<=[.!?])\s+', text.strip())
    return [p for p in parts if p.strip()]

def main():
    global tts, sample_rate
    log_err("Worker started")
    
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
            log_err(f"Invalid JSON: {e}")
            send_json({"ok": False, "error": f"Invalid JSON: {e}"})
            continue
            
        cmd = req.get("cmd")
        if cmd == "ping":
            send_json({"ok": True})
        elif cmd == "load":
            try:
                model_dir = req.get("model_dir")
                log_err(f"Loading Supertonic TTS, model_dir={model_dir}")
                try:
                    from supertonic import TTS
                    if model_dir:
                        tts = TTS(model_dir=model_dir)
                    else:
                        tts = TTS()
                    if hasattr(tts, 'sample_rate'):
                        sample_rate = int(tts.sample_rate)
                except ImportError:
                    log_err("supertonic package not installed")
                    send_json({"ok": False, "error": "supertonic package not installed (install from supertone-oss-archive/supertonic-py)"})
                    continue
                    
                send_json({"ok": True, "sample_rate": sample_rate})
            except Exception as e:
                log_err(f"Load error: {e}\n{traceback.format_exc()}")
                send_json({"ok": False, "error": str(e)})
        elif cmd == "unload":
            try:
                tts = None
                gc.collect()
                send_json({"ok": True})
            except Exception as e:
                send_json({"ok": False, "error": str(e)})
        elif cmd == "synth":
            req_id = req.get("req_id", 0)
            text = req.get("text", "")
            voice = req.get("voice", "M1")
            lang = req.get("lang", "en")
            speed = float(req.get("speed", 1.05))
            steps = int(req.get("steps", 5))
            
            try:
                if tts is None:
                    raise RuntimeError("TTS model not loaded")
                
                sentences = split_sentences(text)
                if not sentences:
                    sentences = [text]
                    
                voice_style = None
                if hasattr(tts, 'get_voice_style'):
                    try:
                        voice_style = tts.get_voice_style(voice)
                    except Exception:
                        voice_style = voice
                else:
                    voice_style = voice

                for sent in sentences:
                    kwargs = {"speed": speed, "steps": steps}
                    try:
                        audio_arr = tts.synthesize(sent, voice_style, **kwargs)
                    except TypeError:
                        try:
                            audio_arr = tts.synthesize(sent, voice_style)
                        except Exception:
                            audio_arr = tts.synthesize(sent)
                            
                    import numpy as np
                    if not isinstance(audio_arr, np.ndarray):
                        audio_arr = np.array(audio_arr, dtype=np.float32)
                    if audio_arr.dtype != np.float32:
                        audio_arr = audio_arr.astype(np.float32)
                    
                    pcm_bytes = audio_arr.tobytes()
                    send_audio(pcm_bytes)
                    
                send_json({"ok": True, "sample_rate": sample_rate}, tag=b'E')
            except Exception as e:
                log_err(f"Synth error: {e}\n{traceback.format_exc()}")
                send_json({"ok": False, "error": str(e)}, tag=b'E')
        else:
            send_json({"ok": False, "error": f"Unknown command: {cmd}"})

if __name__ == '__main__':
    main()
