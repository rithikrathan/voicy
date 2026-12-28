#!/usr/bin/env python3
import sys
import json
import struct
import io
import traceback
import gc

# Try importing sanotts
SANOTTS_AVAILABLE = False
try:
    import sanotts
    SANOTTS_AVAILABLE = True
except ImportError:
    pass

class SanoTTSWorker:
    def __init__(self):
        self.model = None
        self.current_voice = None
        self.sample_rate = 24000

    def send_json_frame(self, tag: bytes, data: dict):
        payload = json.dumps(data).encode("utf-8")
        sys.stdout.buffer.write(tag + struct.pack("<I", len(payload)) + payload)
        sys.stdout.buffer.flush()

    def send_audio_frame(self, pcm_bytes: bytes):
        sys.stdout.buffer.write(b"A" + struct.pack("<I", len(pcm_bytes)) + pcm_bytes)
        sys.stdout.buffer.flush()

    def handle_load(self, msg):
        voice = msg.get("voice", "heart-nano")
        model_dir = msg.get("model_dir")
        
        if not SANOTTS_AVAILABLE:
            self.send_json_frame(b"J", {"ok": False, "error": "sanotts package not installed (run: pip install sanotts)"})
            return

        try:
            if hasattr(sanotts, "load"):
                if model_dir:
                    self.model = sanotts.load(model_dir=model_dir, voice=voice)
                else:
                    self.model = sanotts.load(voice=voice)
            elif hasattr(sanotts, "TTS"):
                self.model = sanotts.TTS(voice=voice, model_dir=model_dir)
            else:
                self.model = sanotts
            
            self.current_voice = voice
            if hasattr(self.model, "sample_rate"):
                self.sample_rate = int(self.model.sample_rate)
            elif hasattr(sanotts, "sample_rate"):
                self.sample_rate = int(sanotts.sample_rate)

            self.send_json_frame(b"J", {"ok": True, "sample_rate": self.sample_rate})
        except Exception as e:
            sys.stderr.write(f"Error loading sanotts: {traceback.format_exc()}\n")
            self.send_json_frame(b"J", {"ok": False, "error": str(e)})

    def handle_synth(self, msg):
        req_id = msg.get("req_id")
        text = msg.get("text", "")
        voice = msg.get("voice", self.current_voice or "heart-nano")

        if not SANOTTS_AVAILABLE:
            self.send_json_frame(b"E", {"ok": False, "error": "sanotts package not installed (run: pip install sanotts)"})
            return
        if self.model is None:
            self.send_json_frame(b"E", {"ok": False, "error": "sanotts model not loaded"})
            return

        try:
            audio_stream = None
            if hasattr(self.model, "stream"):
                audio_stream = self.model.stream(text, voice=voice)
            elif hasattr(self.model, "synthesize_stream"):
                audio_stream = self.model.synthesize_stream(text)
            elif hasattr(self.model, "synth"):
                audio_data = self.model.synth(text, voice=voice)
                if hasattr(audio_data, "tobytes"):
                    raw = audio_data.astype("float32").tobytes()
                else:
                    import numpy as np
                    raw = np.array(audio_data, dtype="float32").tobytes()
                
                chunk_size = 4096 * 4
                for i in range(0, len(raw), chunk_size):
                    self.send_audio_frame(raw[i:i+chunk_size])
                self.send_json_frame(b"E", {"ok": True, "sample_rate": self.sample_rate})
                return

            if audio_stream:
                for chunk in audio_stream:
                    if hasattr(chunk, "tobytes"):
                        raw = chunk.astype("float32").tobytes()
                    else:
                        import numpy as np
                        raw = np.array(chunk, dtype="float32").tobytes()
                    if raw:
                        self.send_audio_frame(raw)
            else:
                audio_data = self.model.synth(text)
                import numpy as np
                raw = np.array(audio_data, dtype="float32").tobytes()
                chunk_size = 4096 * 4
                for i in range(0, len(raw), chunk_size):
                    self.send_audio_frame(raw[i:i+chunk_size])

            self.send_json_frame(b"E", {"ok": True, "sample_rate": self.sample_rate})
        except Exception as e:
            sys.stderr.write(f"Error during synth: {traceback.format_exc()}\n")
            self.send_json_frame(b"E", {"ok": False, "error": str(e)})

    def handle_unload(self):
        self.model = None
        gc.collect()
        self.send_json_frame(b"J", {"ok": True})

    def run(self):
        sys.stderr.write("SanoTTS worker started.\n")
        while True:
            line = sys.stdin.readline()
            if not line:
                break
            line = line.strip()
            if not line:
                continue
            try:
                msg = json.loads(line)
            except json.JSONDecodeError as e:
                sys.stderr.write(f"Invalid JSON: {e}\n")
                continue

            cmd = msg.get("cmd")
            if cmd == "load":
                self.handle_load(msg)
            elif cmd == "synth":
                self.handle_synth(msg)
            elif cmd == "ping":
                self.send_json_frame(b"J", {"ok": True})
            elif cmd == "unload":
                self.handle_unload()
            else:
                sys.stderr.write(f"Unknown command: {cmd}\n")
                self.send_json_frame(b"J", {"ok": False, "error": f"Unknown command {cmd}"})

if __name__ == "__main__":
    worker = SanoTTSWorker()
    worker.run()
