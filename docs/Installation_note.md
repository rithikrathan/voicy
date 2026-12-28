# Installation Notes

Full installation instructions are in the root README, section 3. This note keeps the one detail that is easy to miss: the shared library RUNPATH for the Whisper ONNX adapter.

## Shared Library RUNPATH

`voicy_whisper_onnx_adapter` dynamically links against `libsherpa-onnx-c-api.so`, which the installer places in `~/.local/lib/voicy/`. When the binary is installed to `~/.local/bin/`, it needs an embedded RUNPATH of `$ORIGIN/../lib/voicy` so desktop environments and keybindings can execute it directly without `LD_LIBRARY_PATH`.

Set it after installing the binary:

```bash
patchelf --set-rpath '$ORIGIN/../lib/voicy:$ORIGIN' ~/.local/bin/voicy_whisper_onnx_adapter
```

Or bake it in at build time:

```bash
RUSTFLAGS="-C link-args=-Wl,-rpath,\$ORIGIN/../lib/voicy" cargo build --release -p voicy_whisper_onnx_adapter
```

## Updating an Existing Installation

```bash
systemctl --user stop voicyd.service
install -m 755 target/release/voicy ~/.local/bin/voicy
systemctl --user start voicyd.service
```

Never run `install.sh` autonomously; it restarts the running daemon. See `AGENT.md` section 0.
