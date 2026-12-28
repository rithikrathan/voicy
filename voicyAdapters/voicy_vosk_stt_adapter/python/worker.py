import sys
import json
import os
import gc

def main():
    # Set vosk log level to silent (-1) before import if possible, or right after
    try:
        from vosk import Model, KaldiRecognizer, SetLogLevel
        SetLogLevel(-1)
    except Exception as e:
        sys.stderr.write(f"Failed to import vosk: {e}\n")
        sys.stderr.flush()
        sys.exit(1)

    model = None
    sample_rate = 16000
    words = False

    sys.stderr.write("Vosk worker started\n")
    sys.stderr.flush()

    while True:
        line = sys.stdin.readline()
        if not line:
            break
        line = line.strip()
        if not line:
            continue

        try:
            cmd_obj = json.loads(line)
        except Exception as e:
            sys.stdout.write(json.dumps({"ok": False, "error": f"Invalid JSON: {e}"}) + "\n")
            sys.stdout.flush()
            continue

        cmd = cmd_obj.get("cmd")

        if cmd == "ping":
            sys.stdout.write(json.dumps({"ok": True}) + "\n")
            sys.stdout.flush()

        elif cmd == "load":
            model_dir = cmd_obj.get("model_dir")
            sample_rate = cmd_obj.get("sample_rate", 16000)
            words = cmd_obj.get("words", False)
            if not model_dir or not os.path.exists(model_dir):
                sys.stdout.write(json.dumps({"ok": False, "error": f"Model dir not found: {model_dir}"}) + "\n")
                sys.stdout.flush()
                continue
            try:
                if model is not None:
                    del model
                    gc.collect()
                model = Model(model_dir)
                sys.stdout.write(json.dumps({"ok": True}) + "\n")
                sys.stdout.flush()
                sys.stderr.write(f"Loaded model from {model_dir} (sample_rate={sample_rate}, words={words})\n")
                sys.stderr.flush()
            except Exception as e:
                sys.stdout.write(json.dumps({"ok": False, "error": str(e)}) + "\n")
                sys.stdout.flush()

        elif cmd == "unload":
            model = None
            gc.collect()
            sys.stdout.write(json.dumps({"ok": True}) + "\n")
            sys.stdout.flush()
            sys.stderr.write("Unloaded model\n")
            sys.stderr.flush()

        elif cmd == "transcribe":
            if model is None:
                sys.stdout.write(json.dumps({"ok": False, "error": "Model not loaded"}) + "\n")
                sys.stdout.flush()
                continue

            byte_len = cmd_obj.get("byte_len", 0)
            req_sr = cmd_obj.get("sample_rate", sample_rate)
            grammar = cmd_obj.get("grammar")

            try:
                if grammar is not None:
                    rec = KaldiRecognizer(model, req_sr, json.dumps(grammar))
                else:
                    rec = KaldiRecognizer(model, req_sr)
                rec.SetWords(1 if words else 0)

                # Read exact byte_len raw PCM bytes from stdin
                remaining = byte_len
                chunk_size = 8000
                text_parts = []

                while remaining > 0:
                    to_read = min(remaining, chunk_size)
                    pcm_data = sys.stdin.buffer.read(to_read)
                    if not pcm_data:
                        break
                    remaining -= len(pcm_data)
                    if rec.AcceptWaveform(pcm_data):
                        res = json.loads(rec.Result())
                        t = res.get("text", "").strip()
                        if t:
                            text_parts.append(t)

                final_res = json.loads(rec.FinalResult())
                ft = final_res.get("text", "").strip()
                if ft:
                    text_parts.append(ft)

                full_text = " ".join(text_parts)
                sys.stdout.write(json.dumps({"ok": True, "text": full_text}) + "\n")
                sys.stdout.flush()
            except Exception as e:
                sys.stdout.write(json.dumps({"ok": False, "error": str(e)}) + "\n")
                sys.stdout.flush()
        else:
            sys.stdout.write(json.dumps({"ok": False, "error": f"Unknown command: {cmd}"}) + "\n")
            sys.stdout.flush()

if __name__ == "__main__":
    main()
