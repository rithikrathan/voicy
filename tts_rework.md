# TTS Rework Plan

## Target Models
- **Zyphra ZONOS3-Mini**: https://huggingface.co/Zyphra/ZONOS3-Mini
- **Gradium Phonon 40M EN**: https://huggingface.co/gradium/phonon-40m-en
- **Gradium Phonon 31M EN** *(current)*: https://huggingface.co/gradium/phonon-31m-en
- **Nano Edge TTS Standalone**: https://huggingface.co/drmhse/nano-edge-tts-standalone
- **Kokoro 82M**: https://huggingface.co/hexgrad/Kokoro-82M
- **sanoTTS**: https://huggingface.co/ampixa/sanoTTS
- **Supertonic (`supertonic-py`)**: https://github.com/supertone-oss-archive/supertonic-py.git

## Gradium Phonon (`ptts`) Streaming Generation
- `ptts` (`gradium-ai/xn-ptts`) supports streaming audio generation, yielding bounded PCM chunks iteratively as frames are decoded rather than waiting for the entire utterance to finish synthesizing.
- Current `src/tts/engine/phonon.rs` synthesizes the full utterance before sending a `PlaybackJob` to `rodio::Sink`; switching to `ptts` streaming lets playback start on the first decoded chunks for lower first-audio latency.
