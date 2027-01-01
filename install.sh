#!/usr/bin/env bash
set -e

echo "=== Voicy Automatic Installer ==="

# 1. Check prerequisites
MISSING_DEPS=()
for cmd in cargo rustc patchelf wl-copy wtype pw-play playerctl python3; do
    if ! command -v "$cmd" >/dev/null 2>&1; then
        MISSING_DEPS+=("$cmd")
    fi
done

if [ ${#MISSING_DEPS[@]} -gt 0 ]; then
    echo "Warning: The following dependencies were not found in PATH:"
    for dep in "${MISSING_DEPS[@]}"; do
        echo "   - $dep"
    done
    echo "Please ensure they are installed for full functionality (wl-clipboard, wtype, pipewire, playerctl, python3)."
fi

# 2. Destination directories
BIN_DIR="$HOME/.local/bin"
LIB_DIR="$HOME/.local/lib/voicy"
ADAPTER_LIB_DIR="$LIB_DIR/adapters"
SHARE_DIR="$HOME/.local/share/voicy/assets"
MODELS_DIR="$HOME/.local/share/voicy/models"
SERVICE_DIR="$HOME/.config/systemd/user"
CONFIG_DIR="$HOME/.config/voicy"
WIREPLUMBER_DIR="$HOME/.config/wireplumber/wireplumber.conf.d"

mkdir -p "$BIN_DIR" "$LIB_DIR" "$ADAPTER_LIB_DIR" "$SHARE_DIR" "$MODELS_DIR" "$SERVICE_DIR" "$CONFIG_DIR" "$WIREPLUMBER_DIR"

# 3. Prevent Linux audio DAC wake-up clipping (disable WirePlumber ALSA suspend)
echo "Configuring WirePlumber to prevent audio power-saving clipping..."
cat << 'EOF' > "$WIREPLUMBER_DIR/51-disable-suspend.conf"
monitor.alsa.rules = [
  {
    matches = [
      { node.name = "~alsa_output.*" }
    ],
    actions = {
      update-props = {
        session.suspend-timeout-seconds = 0
      }
    }
  }
]
EOF
systemctl --user restart wireplumber pipewire 2>/dev/null || true

# 4. Whisper STT Models (override via VOICY_WHISPER_MODEL_DIR)
FALLBACK_STT_DIR="$MODELS_DIR/sherpa-onnx-whisper-distil-small.en"
TARGET_STT_DIR="${VOICY_WHISPER_MODEL_DIR:-$FALLBACK_STT_DIR}"

if [ -d "$TARGET_STT_DIR" ]; then
    echo "Found Distil-Whisper model in $TARGET_STT_DIR"
elif [ "${VOICY_SKIP_MODEL_DOWNLOAD:-0}" = "1" ]; then
    echo "Skipping Distil-Whisper model download (VOICY_SKIP_MODEL_DOWNLOAD=1)."
else
    echo "Distil-Whisper model not found locally. Downloading pre-quantized INT8 model (~432MB)..."
    MODEL_URL="https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-whisper-distil-small.en.tar.bz2"
    ARCHIVE_PATH="$MODELS_DIR/sherpa-onnx-whisper-distil-small.en.tar.bz2"

    if command -v aria2c >/dev/null 2>&1; then
        aria2c -c -x 4 -s 4 --auto-file-renaming=false -d "$MODELS_DIR" -o "sherpa-onnx-whisper-distil-small.en.tar.bz2" "$MODEL_URL"
    elif command -v wget >/dev/null 2>&1; then
        wget -c -O "$ARCHIVE_PATH" "$MODEL_URL"
    else
        curl -L -C - -o "$ARCHIVE_PATH" "$MODEL_URL"
    fi

    echo "Extracting model archive to $MODELS_DIR..."
    tar -xjf "$ARCHIVE_PATH" -C "$MODELS_DIR"
    rm -f "$ARCHIVE_PATH"
    echo "Model ready at $FALLBACK_STT_DIR"
fi

# 5. Phonon TTS Models & Voices (override via VOICY_PHONON_MODEL_DIR)
TARGET_TTS_DIR="${VOICY_PHONON_MODEL_DIR:-$MODELS_DIR/phonon-31m-en}"

if [ "${VOICY_SKIP_MODEL_DOWNLOAD:-0}" = "1" ]; then
    echo "Skipping Phonon model download (VOICY_SKIP_MODEL_DOWNLOAD=1)."
else
    mkdir -p "$TARGET_TTS_DIR/voices"
    echo "Verifying Phonon-31M TTS base models in $TARGET_TTS_DIR..."

    BASE_HF_URL="https://huggingface.co/gradium/phonon-31m-en/resolve/main"
    for file in config.json default-voice.safetensors model.q8.gguf tokenizer.json; do
        if [ ! -f "$TARGET_TTS_DIR/$file" ]; then
            echo "Downloading $file from $BASE_HF_URL/$file..."
            curl -L -o "$TARGET_TTS_DIR/$file" "$BASE_HF_URL/$file"
        fi
    done

    VOICE_COUNT=$(find "$TARGET_TTS_DIR/voices" -name "*.safetensors" | wc -l)
    if [ "$VOICE_COUNT" -lt 50 ]; then
        echo "Downloading Phonon voice safetensors into $TARGET_TTS_DIR/voices/..."
        (
            cd "$TARGET_TTS_DIR/voices"
            curl -s https://huggingface.co/gradium/phonon-voices/raw/main/voices.jsonl | python3 -c "
import sys, json, urllib.request, os
voices = []
for line in sys.stdin:
    if not line.strip(): continue
    d = json.loads(line)
    voices.append((d['name'], d['voice_id']))

print(f'Downloading {len(voices)} voices...')
for name, vid in voices:
    safe_name = name.replace('/', '_').replace(' ', '_')
    fn = f'{safe_name}.safetensors'
    if not os.path.exists(fn):
        url = f'https://huggingface.co/gradium/phonon-voices/resolve/main/voices/{vid}.safetensors'
        try:
            urllib.request.urlretrieve(url, fn)
            print(f'Downloaded {safe_name}')
        except Exception as e:
            print(f'Failed {safe_name}: {e}')
"
        )
        echo "Voices download complete ($(find "$TARGET_TTS_DIR/voices" -name "*.safetensors" | wc -l) voices installed)."
    else
        echo "Found $VOICE_COUNT voices already installed in $TARGET_TTS_DIR/voices/."
    fi
fi

# 6. Build Voicy & Adapter Binaries
BUILD_PROFILE="${VOICY_PROFILE:-release}"
STANDALONE_ADAPTERS=(
    voicy_whisper_onnx_adapter
    voicy_phonon_tts_adapter
    voicy_edge_tts_adapter
    voicy_audio_pre_adapter
    voicy_audio_post_adapter
    voicy_text_pre_adapter
    voicy_text_post_adapter
    voicy_dispatch_adapter
    voicy_openai_compat_adapter
    voicy_deepgram_adapter
    voicy_elevenlabs_adapter
    voicy_zonos3_tts_adapter
    voicy_transcribe_cpp_adapter
    template
)
PYTHON_ADAPTERS=(
    voicy_kokoro_tts_adapter
    voicy_nano_edge_tts_adapter
    voicy_sanotts_adapter
    voicy_supertonic_tts_adapter
    voicy_vosk_stt_adapter
)

CARGO_PKGS=(-p voicy)
for pkg in "${STANDALONE_ADAPTERS[@]}" "${PYTHON_ADAPTERS[@]}"; do
    CARGO_PKGS+=(-p "$pkg")
done

echo "Building Voicy and all adapters (profile: $BUILD_PROFILE)..."
cargo build --profile "$BUILD_PROFILE" "${CARGO_PKGS[@]}"
OUT_DIR="target/$BUILD_PROFILE"

# 7. Install assets (only if present in repo)
echo "Installing assets to $SHARE_DIR..."
if [ -f "voicyCore/assets/voices.json" ]; then
    cp -a voicyCore/assets/voices.json "$SHARE_DIR/"
fi
if [ -d "voicyCore/assets/ui" ]; then
    mkdir -p "$SHARE_DIR/ui"
    cp -a voicyCore/assets/ui/* "$SHARE_DIR/ui/" 2>/dev/null || true
fi

# 8. Copy shared libraries
echo "Setting up runtime shared libraries..."
CACHE_LIB_DIR=$(find "$HOME/.cache/sherpa-rs" -name "libsherpa-onnx-c-api.so" 2>/dev/null | head -n 1 | xargs -r dirname)
if [ -n "$CACHE_LIB_DIR" ] && [ -d "$CACHE_LIB_DIR" ]; then
    cp -a "$CACHE_LIB_DIR"/* "$LIB_DIR/"
fi

# 9. Install binaries, Python worker scripts, and patch rpath for ONNX STT adapter
echo "Installing binaries to $BIN_DIR and Python workers to $ADAPTER_LIB_DIR..."
systemctl --user stop voicyd.service 2>/dev/null || true

install -m 755 "$OUT_DIR/voicy" "$BIN_DIR/voicy"
for bin in "${STANDALONE_ADAPTERS[@]}"; do
    install -m 755 "$OUT_DIR/$bin" "$BIN_DIR/$bin"
done

# Each Python-backed adapter gets its own directory so python/worker.py never collides.
# Symlinks in $BIN_DIR work because current_exe() resolves to $ADAPTER_LIB_DIR/<name>/<name>.
for bin in "${PYTHON_ADAPTERS[@]}"; do
    DEST_DIR="$ADAPTER_LIB_DIR/$bin"
    mkdir -p "$DEST_DIR/python"
    install -m 755 "$OUT_DIR/$bin" "$DEST_DIR/$bin"
    install -m 644 "voicyAdapters/$bin/python/worker.py" "$DEST_DIR/python/worker.py"
    ln -sf "$DEST_DIR/$bin" "$BIN_DIR/$bin"
done

if command -v patchelf >/dev/null 2>&1; then
    patchelf --set-rpath '$ORIGIN/../lib/voicy:$ORIGIN' "$BIN_DIR/voicy_whisper_onnx_adapter" 2>/dev/null || true
fi

# 10. Install and enable systemd user service
echo "Configuring systemd user service..."
cat << 'EOF' > "$SERVICE_DIR/voicyd.service"
[Unit]
Description=Voicy Pure Adapter-Only Speech Daemon
After=pipewire.service wireplumber.service pipewire-pulse.service sound.target graphical-session.target
Wants=pipewire.service wireplumber.service
PartOf=graphical-session.target

[Service]
Type=simple
ExecStart=%h/.local/bin/voicy daemon
Restart=on-failure
RestartSec=1
PassEnvironment=WAYLAND_DISPLAY XDG_RUNTIME_DIR

[Install]
WantedBy=default.target
EOF

systemctl --user daemon-reload
systemctl --user enable --now voicyd.service

echo ""
echo "Voicy installed and daemon started successfully!"
echo "Daemon status: $(systemctl --user is-active voicyd.service)"
echo "Example adapter config: docs/adapters/adapters.example.toml -> $CONFIG_DIR/adapters.toml"
echo ""
echo "Quick start:"
echo "   voicy toggle                 # Toggle live recording (routes to locked tmux target or dictation fallback)"
echo "   voicy toggle --btw           # Toggle Agent Mode: auto-prepends /btw with agent rules"
echo "   voicy toggle --dictate       # Pure desktop dictation into focused Wayland window"
echo "   voicy target here            # Lock speech output directly into current tmux pane"
echo "   voicy target clear           # Clear primary target (revert to dictation fallback)"
echo "   voicy target clear <slot>    # Clear target slot"
echo "   voicy target clra            # Clear all targets (primary and all slots)"
echo "   voicy target list            # List all targeted panes (primary and slots)"
echo "   voicy cancel                 # LIFO cancel (cancels active recording, or in-flight transcription)"
echo "   voicy tts \"Hello world\"      # Pipelined lookahead TTS"
echo "   voicy tts --stop             # Stop currently playing speech"
echo "   voicy tts --queue-free       # Halt speech and purge upcoming queue"
echo "   voicy adapter list           # List registered adapters"
echo "   voicy status                 # Detailed status overview (use -s for short raw state)"
