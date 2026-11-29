# Trash Workbench Directory

## Overview & Purpose
The `trash/` directory serves as an isolated Python experimental sandbox and prototyping workbench for the Voicy project. It exists to analyze, debug, and prototype audio pre-processing and silence trimming algorithms on real recorded voice datasets without polluting the core Rust codebase (`src/stt/`).

### Why We Use This Directory
1. **Rapid Algorithm Exploration**: Prototyping audio signal processing filters in Python allows instant tweaking of filter parameters, silence thresholds, and FFT analysis.
2. **Replay Real Dataset Recordings**: Test algorithms against actual microphone captures from `/mnt/sda3/dataset/voice/` rather than synthetic audio.
3. **Interactive Inspection**: Visualizing waveforms and listening to before-and-after audio results via an interactive web dashboard.
4. **Isolate Dependencies**: Keeps heavy scientific Python packages (`gradio`, `scipy`, `numpy`, `soundfile`, `matplotlib`) completely isolated within an internal virtual environment (`trash/venv`).

---

## Directory Contents & File Descriptions

### 1. `trash/app.py`
- **Purpose**: Interactive web-based audio pre-processing dashboard powered by Gradio.
- **Key Features**:
  - **Dataset WAV Selector**: Dropdown to select and inspect real recorded voice samples.
  - **High-Pass Filter**: Configurable RC high-pass filter with frequency cutoff slider (20 Hz - 300 Hz) to reject mic rumble and low-frequency HVAC noise.
  - **Dynamic Silence Trimmer**: Energy RMS-based silence thresholding with configurable frame window (ms) and safety padding margins (ms).
  - **Peak Normalization**: Normalizes output speech to a target peak amplitude without clipping.
  - **Visual Waveforms & Playback**: Side-by-side / stacked audio players with waveform views for raw input and processed output.
  - **Noise Floor Suggestions**: Calls `noise_analyzer.py` to display advisory noise floor and silence threshold recommendations.
  - **UX Features**: Keyboard shortcut (Space) mapped to trigger processing, 10% default playback volume enforcement, fixed control header with scrollable parameter controls.

### 2. `trash/noise_analyzer.py`
- **Purpose**: Automated audio noise signature and acoustic profile analyzer.
- **Key Features**:
  - **Noise Floor Estimation**: Identifies quiet segments using percentile energy filtering (15th percentile RMS).
  - **Speech Level & SNR Calculation**: Computes active speech RMS and estimated signal-to-noise ratio in decibels (dB).
  - **Spectral Energy Distribution**: Evaluates energy ratio below 80 Hz via FFT power spectral density to detect mechanical hum or rumble.
  - **Parameter Recommendations**: Suggests optimal silence RMS threshold and high-pass cutoff frequencies tailored to ambient background conditions.
  - **Advisory Mode**: Returns recommendations for UI display without mutating user settings.

### 3. `trash/reproduce_preprocessor.py`
- **Purpose**: Headless CLI reproduction script mirroring the exact Rust pre-processor logic from `src/stt/audio_preprocessor.rs`.
- **Key Features**:
  - Recreates the arithmetic high-pass RC filter and silence trimming logic in pure Python.
  - Evaluates all 348 dataset WAV recordings to verify how the production preprocessor behaves.
  - Established root cause analysis: verified that the hardcoded 0.005 silence threshold fails to trim ambient room mic noise (~0.0084 RMS).

### 4. `trash/dataset` (Symlink)
- **Target**: `/mnt/sda3/dataset/voice`
- **Purpose**: Provides local access to real voice session audio WAV files recorded by Voicy's STT recorder for reproducible testing.

### 5. `trash/venv/`
- **Purpose**: Dedicated Python virtual environment containing scientific and web runtime dependencies (`gradio`, `numpy`, `scipy`, `soundfile`, `matplotlib`).

### 6. `trash/trash.md`
- **Purpose**: This documentation file describing the workbench architecture, files, and objectives.
