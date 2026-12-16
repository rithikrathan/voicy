use jni::objects::{JClass, JString};
use jni::sys::{jboolean, jbyteArray};
use jni::JNIEnv;
use ptts::checkpoint::read_config;
use ptts::preprocess::Lang;
use ptts::synth::{SpeechOptions, Synth};
use std::path::Path;
use std::sync::Mutex;

static SYNTH: Mutex<Option<Synth>> = Mutex::new(None);

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_voicy_client_VoicyBridge_nativeInitPhonon(
    mut env: JNIEnv,
    _class: JClass,
    model_dir_str: JString,
) -> jboolean {
    let path_str: String = match env.get_string(&model_dir_str) {
        Ok(s) => s.into(),
        Err(_) => return 0,
    };

    let model_dir = Path::new(&path_str);
    let config_path = model_dir.join("config.json");
    let model_path = model_dir.join("model.q8.gguf");
    let tokenizer_path = model_dir.join("tokenizer.json");
    let default_voice_path = model_dir.join("default-voice.safetensors");
    let voices_dir = model_dir.join("voices");

    let cfg = match read_config(&config_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[voicy-android] Failed to read Phonon config: {e}");
            return 0;
        }
    };

    let mut builder = Synth::builder(cfg, &model_path, Lang::En).tokenizer_file(&tokenizer_path);

    if default_voice_path.exists() {
        builder = builder.add_voice("default", &default_voice_path);
    }

    if voices_dir.exists() {
        if let Ok(entries) = std::fs::read_dir(&voices_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().and_then(|s| s.to_str()) == Some("safetensors") {
                    if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                        builder = builder.add_voice(stem, &p);
                    }
                }
            }
        }
    }

    match builder.build() {
        Ok(synth) => {
            let mut guard = match SYNTH.lock() {
                Ok(g) => g,
                Err(e) => e.into_inner(),
            };
            *guard = Some(synth);
            1
        }
        Err(e) => {
            eprintln!("[voicy-android] Failed to build Phonon Synth: {e}");
            0
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_voicy_client_VoicyBridge_nativeSynthesize(
    mut env: JNIEnv,
    _class: JClass,
    text_str: JString,
    voice_str: JString,
) -> jbyteArray {
    let text: String = match env.get_string(&text_str) {
        Ok(s) => s.into(),
        Err(_) => return std::ptr::null_mut(),
    };
    let voice: String = match env.get_string(&voice_str) {
        Ok(s) => s.into(),
        Err(_) => "Alba".to_string(),
    };

    let mut guard = match SYNTH.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };

    let synth = match guard.as_mut() {
        Some(s) => s,
        None => return std::ptr::null_mut(),
    };

    let opts = SpeechOptions {
        voice: Some(voice),
        temperature: None,
        seed: None,
        cfg_coef: None,
        max_tokens_per_chunk: None,
        post_process: None,
    };

    let samples = match synth.say_with(&text, &opts) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("[voicy-android] Synthesis failed: {e}");
            return std::ptr::null_mut();
        }
    };

    let mut pcm_bytes = Vec::with_capacity(samples.len() * 2);
    for sample in samples {
        let clamped = sample.max(-1.0).min(1.0);
        let sample16 = (clamped * 32767.0) as i16;
        pcm_bytes.extend_from_slice(&sample16.to_le_bytes());
    }

    match env.byte_array_from_slice(&pcm_bytes) {
        Ok(arr) => arr.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            if cfg!(debug_assertions) {
                app.handle().plugin(
                    tauri_plugin_log::Builder::default()
                        .level(log::LevelFilter::Info)
                        .build(),
                )?;
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while building tauri application");
}
