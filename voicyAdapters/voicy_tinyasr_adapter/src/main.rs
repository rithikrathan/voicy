use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::io::{self, BufReader};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tinyasr::{Event, Options, Session, Word};
use voicy_protocol::{
    adapter_id, connect_adapter_socket, decode_pcm_mono_f32, recv_core_msg, send_adapter_msg,
    AdapterMsg, AdapterStage, AdapterState, AudioFrame, CoreMsg, FLAG_STREAM_CHUNK, FLAG_STREAM_END,
};

const WORKER_POLL_INTERVAL: Duration = Duration::from_millis(25);
const GENERIC_ERROR_CODE: u16 = 1;
const CANCELLED_ERROR_CODE: u16 = 499;
const EXPECTED_SAMPLE_RATE: u32 = 16_000;
const CAPABILITIES: [&str; 6] = [
    "streaming_stt",
    "vad",
    "eou",
    "lang_control",
    "context_bias",
    "word_timestamps",
];

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn normalize_language_code(raw: &str) -> Result<String, String> {
    let lang = raw.trim().to_ascii_lowercase();
    if lang.is_empty() {
        return Err("language code is required".to_string());
    }
    if lang.len() > 32
        || !lang
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(format!("invalid language code '{}'", raw.trim()));
    }
    Ok(lang)
}

fn normalize_optional_string(field: &str, value: Option<String>) -> Result<Option<String>, String> {
    match value {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                let _ = field;
                Ok(Some(trimmed.to_string()))
            }
        }
        None => Ok(None),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct TinyAsrSettings {
    vad_path: String,
    para_path: Option<String>,
    lid_path: Option<String>,
    default_language: String,
    beam: u32,
    threads: u32,
    low_cpu: bool,
    context_title: Option<String>,
    context_description: Option<String>,
    context_caption: Option<String>,
    vocab_path: Option<String>,
    context_phrases: Vec<String>,
    context_score: Option<f32>,
    preload: bool,
}

impl Default for TinyAsrSettings {
    fn default() -> Self {
        Self {
            vad_path: String::new(),
            para_path: None,
            lid_path: None,
            default_language: "en".to_string(),
            beam: 4,
            threads: 4,
            low_cpu: false,
            context_title: None,
            context_description: None,
            context_caption: None,
            vocab_path: None,
            context_phrases: Vec::new(),
            context_score: None,
            preload: true,
        }
    }
}

fn normalize_context_phrases(raw: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut phrases = Vec::new();
    for phrase in raw {
        let phrase = phrase.trim();
        if phrase.is_empty() {
            continue;
        }
        if seen.insert(phrase.to_lowercase()) {
            phrases.push(phrase.to_string());
        }
    }
    phrases
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct VocabFile {
    score: Option<f32>,
    phrases: Vec<String>,
    groups: BTreeMap<String, Vec<String>>,
}

fn parse_vocab_toml(raw: &str) -> Result<(Vec<String>, Option<f32>), String> {
    let parsed: VocabFile = toml::from_str(raw).map_err(|e| format!("TOML parse error: {}", e))?;
    let mut merged = parsed.phrases;
    for group_phrases in parsed.groups.into_values() {
        merged.extend(group_phrases);
    }
    let phrases = normalize_context_phrases(merged);
    if phrases.len() > tinyasr::MAX_EXPLICIT_PHRASES {
        eprintln!(
            "[tinyasr] warning: vocab contains {} phrases, exceeding MAX_EXPLICIT_PHRASES ({}); trailing entries will be ignored by tinyasr",
            phrases.len(),
            tinyasr::MAX_EXPLICIT_PHRASES
        );
    }
    let score = match parsed.score {
        Some(score) if score.is_finite() && score > 0.0 => Some(score),
        Some(score) => {
            eprintln!(
                "[tinyasr] warning: ignoring invalid vocab score {} (must be positive and finite)",
                score
            );
            None
        }
        None => None,
    };
    Ok((phrases, score))
}

#[derive(Debug, Default)]
struct VocabCache {
    path: Option<PathBuf>,
    last_mtime: Option<SystemTime>,
    last_len: Option<u64>,
    phrases: Vec<String>,
    score: Option<f32>,
    loaded_once: bool,
}

impl VocabCache {
    fn set_path(&mut self, path: Option<PathBuf>) {
        if self.path != path {
            self.path = path;
            self.last_mtime = None;
            self.last_len = None;
            self.phrases.clear();
            self.score = None;
            self.loaded_once = false;
        }
    }

    fn reload_if_needed(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let metadata = match std::fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(e) => {
                eprintln!(
                    "[tinyasr] warning: failed to stat vocab file '{}': {}",
                    path.display(),
                    e
                );
                return;
            }
        };
        let mtime = metadata.modified().ok();
        let len = Some(metadata.len());
        if self.loaded_once && mtime == self.last_mtime && len == self.last_len {
            return;
        }
        let raw = match std::fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(e) => {
                eprintln!(
                    "[tinyasr] warning: failed to read vocab file '{}': {}",
                    path.display(),
                    e
                );
                return;
            }
        };
        match parse_vocab_toml(&raw) {
            Ok((phrases, score)) => {
                self.phrases = phrases;
                self.score = score;
                self.last_mtime = mtime;
                self.last_len = len;
                self.loaded_once = true;
                eprintln!(
                    "[tinyasr] loaded {} vocab phrases from '{}'",
                    self.phrases.len(),
                    path.display()
                );
            }
            Err(e) => {
                eprintln!(
                    "[tinyasr] warning: failed to parse vocab file '{}': {}; keeping {} cached phrases",
                    path.display(),
                    e,
                    self.phrases.len()
                );
                self.last_mtime = mtime;
                self.last_len = len;
                self.loaded_once = true;
            }
        }
    }

    fn as_override(&self) -> Option<(&[String], Option<f32>)> {
        if self.path.is_none() || self.phrases.is_empty() {
            None
        } else {
            Some((&self.phrases, self.score))
        }
    }
}

impl TinyAsrSettings {
    fn validate(mut self) -> Result<Self, String> {
        self.vad_path = self.vad_path.trim().to_string();
        if self.vad_path.is_empty() {
            return Err("settings.vad_path is required".to_string());
        }
        self.para_path = normalize_optional_string("para_path", self.para_path)?;
        self.lid_path = normalize_optional_string("lid_path", self.lid_path)?;
        self.default_language = normalize_language_code(&self.default_language)
            .map_err(|e| format!("settings.default_language: {}", e))?;
        if self.beam == 0 {
            return Err("settings.beam must be greater than 0".to_string());
        }
        if self.threads == 0 {
            return Err("settings.threads must be greater than 0".to_string());
        }
        self.context_title = normalize_optional_string("context_title", self.context_title)?;
        self.context_description =
            normalize_optional_string("context_description", self.context_description)?;
        self.context_caption = normalize_optional_string("context_caption", self.context_caption)?;
        self.vocab_path = normalize_optional_string("vocab_path", self.vocab_path)?;
        self.context_phrases = normalize_context_phrases(self.context_phrases);
        if let Some(score) = self.context_score {
            if !score.is_finite() {
                return Err("settings.context_score must be finite".to_string());
            }
        }
        Ok(self)
    }
}

#[derive(Debug, Deserialize)]
struct RawPackConfig {
    #[serde(default)]
    path: String,
    #[serde(default)]
    languages: Vec<String>,
    #[serde(default)]
    priority: i64,
}

#[derive(Debug, Clone, PartialEq)]
struct PackConfig {
    alias: String,
    path: PathBuf,
    languages: Vec<String>,
    priority: i64,
    order: usize,
}

#[derive(Debug, Clone, PartialEq)]
struct PackCatalog {
    packs: Vec<PackConfig>,
}

impl PackCatalog {
    fn new(packs: Vec<PackConfig>) -> Self {
        Self { packs }
    }

    fn resolve_index(&self, lang: &str) -> Option<usize> {
        let lang = lang.trim();
        self.packs
            .iter()
            .enumerate()
            .filter(|(_, pack)| {
                pack.languages
                    .iter()
                    .any(|candidate| candidate.eq_ignore_ascii_case(lang))
            })
            .min_by(|(_, a), (_, b)| {
                b.priority
                    .cmp(&a.priority)
                    .then_with(|| a.order.cmp(&b.order))
                    .then_with(|| a.alias.cmp(&b.alias))
            })
            .map(|(index, _)| index)
    }

    fn languages(&self) -> Vec<String> {
        let mut languages = BTreeSet::new();
        for pack in &self.packs {
            for lang in &pack.languages {
                languages.insert(lang.clone());
            }
        }
        languages.into_iter().collect()
    }

    fn pack_refcounts(&self, loaded_languages: &[String]) -> HashMap<usize, usize> {
        let mut counts = HashMap::new();
        for lang in loaded_languages {
            if let Some(index) = self.resolve_index(lang) {
                *counts.entry(index).or_insert(0) += 1;
            }
        }
        counts
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct PersistedSttState {
    active_language: Option<String>,
    loaded_languages: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq)]
struct TinyAsrConfig {
    settings: TinyAsrSettings,
    catalog: PackCatalog,
    active_language: String,
    loaded_languages: Vec<String>,
}

impl TinyAsrConfig {
    fn parse_init_config(value: &Value) -> Result<Self, String> {
        let object = value
            .as_object()
            .ok_or_else(|| "init config must be a JSON object".to_string())?;

        let settings: TinyAsrSettings = match object.get("settings") {
            Some(raw) => serde_json::from_value(raw.clone())
                .map_err(|e| format!("invalid settings: {}", e))?,
            None => TinyAsrSettings::default(),
        };
        let settings = settings.validate()?;

        let models_value = object
            .get("models")
            .ok_or_else(|| "init config is missing 'models'".to_string())?;
        let models_object = models_value
            .as_object()
            .ok_or_else(|| "init config 'models' must be an object".to_string())?;
        if models_object.is_empty() {
            return Err("no TinyASR model packs configured".to_string());
        }

        let mut packs = Vec::with_capacity(models_object.len());
        for (order, (alias, raw)) in models_object.iter().enumerate() {
            let alias = alias.trim();
            if alias.is_empty() {
                return Err("TinyASR model pack alias must not be empty".to_string());
            }
            let raw: RawPackConfig = serde_json::from_value(raw.clone())
                .map_err(|e| format!("invalid TinyASR model pack '{}': {}", alias, e))?;
            let path = raw.path.trim();
            if path.is_empty() {
                return Err(format!("TinyASR model pack '{}' is missing 'path'", alias));
            }
            let path = PathBuf::from(path);
            if !path.is_absolute() {
                return Err(format!(
                    "TinyASR model pack '{}' path must be absolute: {}",
                    alias,
                    path.display()
                ));
            }
            if raw.languages.is_empty() {
                return Err(format!(
                    "TinyASR model pack '{}' must declare at least one language",
                    alias
                ));
            }
            let mut languages = Vec::new();
            for raw_lang in raw.languages {
                let lang = normalize_language_code(&raw_lang)
                    .map_err(|e| format!("TinyASR model pack '{}': {}", alias, e))?;
                if !languages.contains(&lang) {
                    languages.push(lang);
                }
            }
            packs.push(PackConfig {
                alias: alias.to_string(),
                path,
                languages,
                priority: raw.priority,
                order,
            });
        }
        let catalog = PackCatalog::new(packs);

        if catalog.resolve_index(&settings.default_language).is_none() {
            return Err(format!(
                "settings.default_language '{}' is not covered by any configured TinyASR model pack",
                settings.default_language
            ));
        }

        let persisted: Option<PersistedSttState> = match object.get("stt_state") {
            None | Some(Value::Null) => None,
            Some(raw) => Some(
                serde_json::from_value(raw.clone())
                    .map_err(|e| format!("invalid stt_state: {}", e))?,
            ),
        };

        let mut active_language = match persisted
            .as_ref()
            .and_then(|state| state.active_language.as_deref())
            .map(str::trim)
            .filter(|lang| !lang.is_empty())
        {
            Some(raw) => {
                let lang = normalize_language_code(raw)
                    .map_err(|e| format!("stt_state.active_language: {}", e))?;
                if catalog.resolve_index(&lang).is_none() {
                    eprintln!(
                        "[tinyasr] persisted active language '{}' is not covered by configured packs; using '{}'",
                        lang, settings.default_language
                    );
                    settings.default_language.clone()
                } else {
                    lang
                }
            }
            None => settings.default_language.clone(),
        };

        let mut loaded_languages = Vec::new();
        if let Some(raw_loaded) = persisted
            .as_ref()
            .and_then(|state| state.loaded_languages.as_ref())
        {
            for raw_lang in raw_loaded {
                let lang = normalize_language_code(raw_lang)
                    .map_err(|e| format!("stt_state.loaded_languages: {}", e))?;
                if catalog.resolve_index(&lang).is_none() {
                    eprintln!(
                        "[tinyasr] skipping persisted loaded language '{}' not covered by configured packs",
                        lang
                    );
                    continue;
                }
                if !loaded_languages.contains(&lang) {
                    loaded_languages.push(lang);
                }
            }
        } else {
            loaded_languages.push(active_language.clone());
        }
        if !loaded_languages.contains(&active_language) {
            active_language = active_language.trim().to_string();
            loaded_languages.push(active_language.clone());
        }

        Ok(Self {
            settings,
            catalog,
            active_language,
            loaded_languages,
        })
    }
}

#[derive(Debug, Clone)]
struct ResolvedContext {
    title: Option<String>,
    description: Option<String>,
    caption: Option<String>,
    phrases: Vec<String>,
    score: f32,
}

fn meta_string(meta: Option<&Value>, key: &str) -> Option<String> {
    meta.and_then(|value| value.get(key))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn meta_phrases(meta: Option<&Value>, key: &str) -> Option<Vec<String>> {
    let items = meta?.get(key)?.as_array()?;
    let phrases = normalize_context_phrases(
        items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
    );
    if phrases.is_empty() { None } else { Some(phrases) }
}

fn resolve_context(
    settings: &TinyAsrSettings,
    vocab: Option<(&[String], Option<f32>)>,
    meta: Option<&Value>,
) -> ResolvedContext {
    let title = meta_string(meta, "context_title").or_else(|| settings.context_title.clone());
    let description =
        meta_string(meta, "context_description").or_else(|| settings.context_description.clone());
    let caption = meta_string(meta, "context_caption").or_else(|| settings.context_caption.clone());
    let vocab_phrases = vocab.and_then(|(phrases, _)| {
        if phrases.is_empty() {
            None
        } else {
            Some(phrases.to_vec())
        }
    });
    let vocab_score = vocab.and_then(|(_, score)| score);
    let phrases = meta_phrases(meta, "context_phrases")
        .or(vocab_phrases)
        .or_else(|| {
            if settings.context_phrases.is_empty() {
                None
            } else {
                Some(settings.context_phrases.clone())
            }
        })
        .unwrap_or_default();
    let score = meta
        .and_then(|value| value.get("context_score"))
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite())
        .map(|value| value as f32)
        .or(vocab_score)
        .or(settings.context_score)
        .unwrap_or(tinyasr::DEFAULT_CONTEXT_SCORE);
    ResolvedContext {
        title,
        description,
        caption,
        phrases,
        score,
    }
}

fn apply_context(session: &mut Session<'_>, context: &ResolvedContext) {
    if !context.phrases.is_empty() {
        let phrases: Vec<&str> = context.phrases.iter().map(String::as_str).collect();
        session.set_context_phrases(&phrases, context.score);
        return;
    }
    let mut sources: Vec<(&str, f32)> = Vec::new();
    if let Some(title) = context.title.as_deref() {
        let title = title.trim();
        if !title.is_empty() {
            sources.push((title, 2.0));
        }
    }
    if let Some(caption) = context.caption.as_deref() {
        let caption = caption.trim();
        if !caption.is_empty() {
            sources.push((caption, 1.3));
        }
    }
    if let Some(description) = context.description.as_deref() {
        let description = description.trim();
        if !description.is_empty() {
            sources.push((description, 1.0));
        }
    }
    session.set_context(&sources, context.score);
}

fn session_options(settings: &TinyAsrSettings) -> Options {
    let mut options = Options::default();
    options.beam = settings.beam.max(1) as usize;
    options.low_cpu = settings.low_cpu;
    options
}

fn load_pack_models(settings: &TinyAsrSettings, pack: &PackConfig) -> Result<tinyasr::Models, String> {
    let mut models = tinyasr::Models::load_file(&pack.path, &settings.vad_path).map_err(|e| {
        format!(
            "failed to load TinyASR pack '{}' ({}): {}",
            pack.alias,
            pack.path.display(),
            e
        )
    })?;
    if let Some(para_path) = settings.para_path.as_deref() {
        models
            .set_para_file(Some(Path::new(para_path)))
            .map_err(|e| {
                format!(
                    "failed to load TinyASR paragraph model '{}' for pack '{}': {}",
                    para_path, pack.alias, e
                )
            })?;
    }
    models.set_threads(settings.threads.max(1) as usize);
    Ok(models)
}

struct AdapterRuntime {
    config: Option<TinyAsrConfig>,
    active_language: String,
    loaded_languages: Vec<String>,
    handles: HashMap<usize, Arc<tinyasr::Models>>,
    vocab_cache: VocabCache,
}

impl AdapterRuntime {
    fn new() -> Self {
        Self {
            config: None,
            active_language: String::new(),
            loaded_languages: Vec::new(),
            handles: HashMap::new(),
            vocab_cache: VocabCache::default(),
        }
    }

    fn resolve_context(&mut self, settings: &TinyAsrSettings, meta: Option<&Value>) -> ResolvedContext {
        self.vocab_cache.reload_if_needed();
        resolve_context(settings, self.vocab_cache.as_override(), meta)
    }

    fn configure(&mut self, config: TinyAsrConfig) -> Vec<String> {
        let preload = config.settings.preload;
        let loaded = config.loaded_languages.clone();
        let active = config.active_language.clone();
        let lid_configured = config.settings.lid_path.clone();
        let vocab_path = config.settings.vocab_path.as_deref().map(PathBuf::from);
        self.config = Some(config);
        self.active_language = active;
        self.loaded_languages = loaded;
        self.handles.clear();
        self.vocab_cache.set_path(vocab_path);
        self.vocab_cache.reload_if_needed();
        if let Some(lid_path) = lid_configured {
            eprintln!(
                "[tinyasr] settings.lid_path '{}' is configured; spoken-language detection is not used by streaming recognition (session language comes from stt_state/meta)",
                lid_path
            );
        }
        let mut errors = Vec::new();
        if preload {
            let loaded = self.loaded_languages.clone();
            for lang in loaded {
                if let Err(e) = self.ensure_handle_for_language(&lang) {
                    errors.push(format!("failed to preload language '{}': {}", lang, e));
                }
            }
        }
        errors
    }

    fn drop_models(&mut self) {
        self.handles.clear();
    }

    fn pack_index(&self, lang: &str) -> Result<usize, String> {
        let config = self
            .config
            .as_ref()
            .ok_or_else(|| "TinyASR adapter is not initialized".to_string())?;
        config.catalog.resolve_index(lang).ok_or_else(|| {
            format!(
                "language '{}' is not covered by any configured TinyASR model pack",
                lang
            )
        })
    }

    fn ensure_handle_for_index(&mut self, index: usize) -> Result<(), String> {
        if self.handles.contains_key(&index) {
            return Ok(());
        }
        let (settings, pack) = {
            let config = self
                .config
                .as_ref()
                .ok_or_else(|| "TinyASR adapter is not initialized".to_string())?;
            let pack = config
                .catalog
                .packs
                .get(index)
                .ok_or_else(|| format!("internal error: missing TinyASR pack index {}", index))?;
            (config.settings.clone(), pack.clone())
        };
        let models = load_pack_models(&settings, &pack)?;
        self.handles.insert(index, Arc::new(models));
        Ok(())
    }

    fn ensure_handle_for_language(&mut self, lang: &str) -> Result<usize, String> {
        let index = self.pack_index(lang)?;
        self.ensure_handle_for_index(index)?;
        Ok(index)
    }

    fn load_language(&mut self, lang: &str) -> Result<(), String> {
        let lang = normalize_language_code(lang)?;
        let index = self.ensure_handle_for_language(&lang)?;
        if !self.loaded_languages.contains(&lang) {
            self.loaded_languages.push(lang);
        }
        let _ = index;
        Ok(())
    }

    fn unload_language(&mut self, lang: &str) -> Result<(), String> {
        let lang = normalize_language_code(lang)?;
        if self.active_language == lang {
            return Err(format!(
                "cannot unload active language '{}'; switch with 'use' first",
                lang
            ));
        }
        if !self.loaded_languages.iter().any(|loaded| loaded == &lang) {
            return Err(format!("language '{}' is not loaded", lang));
        }
        self.loaded_languages.retain(|loaded| loaded != &lang);
        let counts = self
            .config
            .as_ref()
            .ok_or_else(|| "TinyASR adapter is not initialized".to_string())?
            .catalog
            .pack_refcounts(&self.loaded_languages);
        self.handles.retain(|index, _| counts.contains_key(index));
        Ok(())
    }

    fn use_language(&mut self, lang: &str) -> Result<(), String> {
        let lang = normalize_language_code(lang)?;
        self.load_language(&lang)?;
        self.active_language = lang;
        Ok(())
    }

    fn check_language_loaded(&self, lang: &str) -> Result<(), String> {
        let lang = normalize_language_code(lang)?;
        if !self.loaded_languages.iter().any(|loaded| loaded == &lang) {
            return Err(format!(
                "language '{}' is not loaded; load it with 'voicy stt load {}'",
                lang, lang
            ));
        }
        self.pack_index(&lang)?;
        Ok(())
    }

    fn models_for_language(&mut self, lang: &str) -> Result<Arc<tinyasr::Models>, String> {
        let lang = normalize_language_code(lang)?;
        self.check_language_loaded(&lang)?;
        let index = self.ensure_handle_for_language(&lang)?;
        self.handles
            .get(&index)
            .cloned()
            .ok_or_else(|| format!("TinyASR pack handle for '{:?}' was not loaded", index))
    }

    fn languages(&self) -> Vec<String> {
        self.config
            .as_ref()
            .map(|config| config.catalog.languages())
            .unwrap_or_default()
    }

    fn loaded_packs(&self) -> Vec<String> {
        let Some(config) = self.config.as_ref() else {
            return Vec::new();
        };
        let mut aliases: Vec<String> = self
            .handles
            .keys()
            .filter_map(|index| config.catalog.packs.get(*index))
            .map(|pack| pack.alias.clone())
            .collect();
        aliases.sort();
        aliases
    }

    fn base_response(&self, ok: bool) -> Value {
        let active = if self.config.is_some() {
            Value::String(self.active_language.clone())
        } else {
            Value::Null
        };
        json!({
            "ok": ok,
            "languages": self.languages(),
            "active_language": active,
            "loaded_languages": self.loaded_languages,
            "loaded_packs": self.loaded_packs(),
        })
    }

    fn error_response(&self, error: impl Into<String>) -> Value {
        let mut response = self.base_response(false);
        if let Some(object) = response.as_object_mut() {
            object.insert("error".to_string(), Value::String(error.into()));
        }
        response
    }

    fn control(&mut self, payload: &Value) -> Value {
        let raw_op = payload
            .get("op")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let op = if raw_op == "set" { "use" } else { raw_op.as_str() };
        if self.config.is_none() {
            return self.error_response("TinyASR adapter is not initialized");
        }
        match op {
            "list" | "status" => self.base_response(true),
            "load" | "unload" | "use" => {
                let raw_lang = match payload.get("language").and_then(Value::as_str) {
                    Some(lang) if !lang.trim().is_empty() => lang,
                    _ => return self.error_response(format!("'{}' requires a language code", op)),
                };
                let lang = match normalize_language_code(raw_lang) {
                    Ok(lang) => lang,
                    Err(e) => return self.error_response(e),
                };
                let result = match op {
                    "load" => self.load_language(&lang),
                    "unload" => self.unload_language(&lang),
                    "use" => self.use_language(&lang),
                    _ => unreachable!(),
                };
                match result {
                    Ok(()) => self.base_response(true),
                    Err(e) => self.error_response(e),
                }
            }
            "" => self.error_response("missing 'op' field"),
            other => self.error_response(format!(
                "unknown STT language control operation '{}'",
                other
            )),
        }
    }
}

fn words_text<'a>(words: impl IntoIterator<Item = &'a Word>) -> String {
    let mut out = String::new();
    for word in words {
        if !word.join && !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&word.text);
    }
    out
}

fn word_to_json(word: &Word) -> Value {
    json!({
        "text": word.text,
        "start": word.start as f64,
        "end": word.end as f64,
    })
}

fn words_to_json(words: &[Word]) -> Value {
    Value::Array(words.iter().map(word_to_json).collect())
}

fn event_to_payload(event: Event) -> Value {
    match event {
        Event::Commit(words) => {
            let text = words_text(words.iter());
            json!({
                "kind": "commit",
                "text": text,
                "words": words_to_json(&words),
            })
        }
        Event::Replace(words) => {
            let text = words_text(words.iter());
            json!({
                "kind": "replace",
                "text": text,
                "words": words_to_json(&words),
            })
        }
        Event::Partial { open, tail } => {
            let text = words_text(open.iter().chain(tail.iter()));
            let words: Vec<Value> = open.iter().chain(tail.iter()).map(word_to_json).collect();
            json!({
                "kind": "partial",
                "text": text,
                "words": words,
            })
        }
        Event::Eou { at, p } => {
            json!({
                "kind": "eou",
                "at": at as f64,
                "p": p as f64,
            })
        }
    }
}

fn decode_stream_audio(audio: &AudioFrame) -> Result<Vec<f32>, String> {
    if audio.sample_rate != EXPECTED_SAMPLE_RATE {
        return Err(format!(
            "TinyASR expects 16 kHz audio, got {} Hz",
            audio.sample_rate
        ));
    }
    decode_pcm_mono_f32(audio)
}

struct ControlFlags {
    shutdown: AtomicBool,
    suspend: AtomicBool,
    canceled: Mutex<HashSet<u64>>,
}

impl ControlFlags {
    fn new() -> Self {
        Self {
            shutdown: AtomicBool::new(false),
            suspend: AtomicBool::new(false),
            canceled: Mutex::new(HashSet::new()),
        }
    }

    fn cancel(&self, req_id: u64) {
        lock(&self.canceled).insert(req_id);
    }

    fn is_canceled(&self, req_id: u64) -> bool {
        lock(&self.canceled).contains(&req_id)
    }

    fn clear_cancel(&self, req_id: u64) {
        lock(&self.canceled).remove(&req_id);
    }
}

#[derive(Clone)]
struct WorkerContext {
    writer: Arc<Mutex<UnixStream>>,
    flags: Arc<ControlFlags>,
    name: String,
}

enum WorkerTask {
    Init {
        config: Value,
    },
    Ping,
    Resume,
    RequestJson {
        req_id: u64,
        payload: Value,
    },
    RequestAudio {
        req_id: u64,
        audio: AudioFrame,
        meta: Option<Value>,
    },
    RequestAudioStream {
        req_id: u64,
        audio: AudioFrame,
        meta: Option<Value>,
        flags: u8,
    },
    Unsupported {
        req_id: u64,
        kind: &'static str,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamInterrupt {
    Canceled,
    Suspended,
    Shutdown,
}

#[derive(Debug)]
enum RequestFailure {
    Cancelled,
    Shutdown,
    Message(String),
}

impl From<String> for RequestFailure {
    fn from(message: String) -> Self {
        RequestFailure::Message(message)
    }
}

fn send_adapter(ctx: &WorkerContext, msg: &AdapterMsg) -> io::Result<()> {
    let mut writer = lock(&ctx.writer);
    send_adapter_msg(&mut *writer, msg)
}

fn transition(
    ctx: &WorkerContext,
    current_state: &mut AdapterState,
    next: AdapterState,
) -> io::Result<()> {
    if *current_state == next {
        return Ok(());
    }
    current_state
        .try_transition(next)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    send_adapter(ctx, &AdapterMsg::StateChanged { state: next })
}

fn send_request_error(
    ctx: &WorkerContext,
    req_id: Option<u64>,
    code: u16,
    message: impl Into<String>,
) {
    if let Err(e) = send_adapter(
        ctx,
        &AdapterMsg::Error {
            req_id,
            code,
            message: message.into(),
        },
    ) {
        eprintln!(
            "[tinyasr:{}] failed to send error (req {:?}): {}",
            ctx.name, req_id, e
        );
    }
}

fn send_response_json(
    ctx: &WorkerContext,
    req_id: u64,
    payload: Value,
    flags: u8,
) -> io::Result<()> {
    send_adapter(
        ctx,
        &AdapterMsg::ResponseJson {
            req_id,
            payload,
            flags,
        },
    )
}

fn emit_stream_events(ctx: &WorkerContext, req_id: u64, events: Vec<Event>) -> io::Result<()> {
    for event in events {
        send_response_json(ctx, req_id, event_to_payload(event), FLAG_STREAM_CHUNK)?;
    }
    Ok(())
}

fn stream_interrupt(flags: &ControlFlags, req_id: u64) -> Option<StreamInterrupt> {
    if flags.shutdown.load(Ordering::SeqCst) {
        Some(StreamInterrupt::Shutdown)
    } else if flags.suspend.load(Ordering::SeqCst) {
        Some(StreamInterrupt::Suspended)
    } else if flags.is_canceled(req_id) {
        Some(StreamInterrupt::Canceled)
    } else {
        None
    }
}

fn request_interrupt(ctx: &WorkerContext, req_id: u64) -> Option<RequestFailure> {
    if ctx.flags.shutdown.load(Ordering::SeqCst) {
        Some(RequestFailure::Shutdown)
    } else if ctx.flags.is_canceled(req_id) {
        Some(RequestFailure::Cancelled)
    } else {
        None
    }
}

fn abort_stream<'m>(
    ctx: &WorkerContext,
    runtime: &mut AdapterRuntime,
    current_state: &mut AdapterState,
    req_id: u64,
    interrupt: StreamInterrupt,
    session: Option<Session<'m>>,
) -> bool {
    send_request_error(ctx, Some(req_id), CANCELLED_ERROR_CODE, "Cancelled");
    drop(session);
    ctx.flags.clear_cancel(req_id);
    match interrupt {
        StreamInterrupt::Canceled => {
            let _ = transition(ctx, current_state, AdapterState::IDLE);
            false
        }
        StreamInterrupt::Suspended => {
            runtime.drop_models();
            let _ = transition(ctx, current_state, AdapterState::IDLE);
            let _ = transition(ctx, current_state, AdapterState::SUSPEND);
            ctx.flags.suspend.store(false, Ordering::SeqCst);
            false
        }
        StreamInterrupt::Shutdown => {
            runtime.drop_models();
            let _ = transition(ctx, current_state, AdapterState::HALT);
            true
        }
    }
}

const MAX_CLOSED_STREAMS: usize = 64;

fn mark_closed_stream(closed: &mut VecDeque<u64>, req_id: u64) {
    if closed.contains(&req_id) {
        return;
    }
    while closed.len() >= MAX_CLOSED_STREAMS {
        closed.pop_front();
    }
    closed.push_back(req_id);
}

fn handle_control(
    ctx: &WorkerContext,
    runtime: &mut AdapterRuntime,
    current_state: &mut AdapterState,
    req_id: u64,
    payload: &Value,
) -> bool {
    if let Some(failure) = request_interrupt(ctx, req_id) {
        match failure {
            RequestFailure::Cancelled => {
                send_request_error(ctx, Some(req_id), CANCELLED_ERROR_CODE, "Cancelled");
                false
            }
            RequestFailure::Shutdown => {
                runtime.drop_models();
                let _ = transition(ctx, current_state, AdapterState::HALT);
                true
            }
            RequestFailure::Message(_) => false,
        }
    } else if *current_state != AdapterState::IDLE {
        send_request_error(
            ctx,
            Some(req_id),
            409,
            format!("Adapter not IDLE (state: {:?})", current_state),
        );
        false
    } else {
        if let Err(e) = transition(ctx, current_state, AdapterState::BUSY) {
            send_request_error(
                ctx,
                Some(req_id),
                409,
                format!("Failed to transition to BUSY: {}", e),
            );
            return false;
        }
        let response = runtime.control(payload);
        if let Err(e) = send_response_json(ctx, req_id, response, FLAG_STREAM_END) {
            eprintln!(
                "[tinyasr:{}] failed to send language control response: {}",
                ctx.name, e
            );
        }
        if ctx.flags.shutdown.load(Ordering::SeqCst) {
            runtime.drop_models();
            let _ = transition(ctx, current_state, AdapterState::IDLE);
            let _ = transition(ctx, current_state, AdapterState::HALT);
            true
        } else {
            let _ = transition(ctx, current_state, AdapterState::IDLE);
            false
        }
    }
}

fn apply_audio_events(events: Vec<Event>, committed: &mut Vec<Word>) {
    for event in events {
        match event {
            Event::Commit(words) => committed.extend(words),
            Event::Replace(words) => *committed = words,
            Event::Partial { .. } | Event::Eou { .. } => {}
        }
    }
}

fn execute_request_audio(
    ctx: &WorkerContext,
    runtime: &mut AdapterRuntime,
    req_id: u64,
    audio: &AudioFrame,
    meta: Option<&Value>,
) -> Result<(String, String), RequestFailure> {
    if let Some(failure) = request_interrupt(ctx, req_id) {
        return Err(failure);
    }
    let samples = decode_stream_audio(audio)?;
    let lang = match meta_string(meta, "language") {
        Some(raw) => normalize_language_code(&raw)?,
        None => runtime.active_language.clone(),
    };
    if runtime.config.is_none() {
        return Err(RequestFailure::Message(
            "TinyASR adapter is not initialized".to_string(),
        ));
    }
    runtime.check_language_loaded(&lang)?;
    if samples.is_empty() {
        return Ok((String::new(), lang));
    }
    if let Some(failure) = request_interrupt(ctx, req_id) {
        return Err(failure);
    }

    let models = runtime.models_for_language(&lang)?;
    if let Some(failure) = request_interrupt(ctx, req_id) {
        return Err(failure);
    }
    let settings = runtime
        .config
        .as_ref()
        .map(|config| config.settings.clone())
        .ok_or_else(|| RequestFailure::Message("TinyASR adapter is not initialized".to_string()))?;
    let context = runtime.resolve_context(&settings, meta);
    let mut session = Session::new(models.as_ref(), &lang, session_options(&settings))
        .map_err(RequestFailure::Message)?;
    apply_context(&mut session, &context);

    let mut committed: Vec<Word> = Vec::new();
    apply_audio_events(session.push(&samples), &mut committed);
    if let Some(failure) = request_interrupt(ctx, req_id) {
        return Err(failure);
    }
    apply_audio_events(session.finish(), &mut committed);
    if let Some(failure) = request_interrupt(ctx, req_id) {
        return Err(failure);
    }
    let text = words_text(committed.iter()).trim().to_string();
    Ok((text, lang))
}

fn handle_request_audio(
    ctx: &WorkerContext,
    runtime: &mut AdapterRuntime,
    current_state: &mut AdapterState,
    req_id: u64,
    audio: &AudioFrame,
    meta: Option<&Value>,
) -> bool {
    if *current_state != AdapterState::IDLE {
        send_request_error(
            ctx,
            Some(req_id),
            409,
            format!("Adapter not IDLE (state: {:?})", current_state),
        );
        return false;
    }
    if let Some(failure) = request_interrupt(ctx, req_id) {
        match failure {
            RequestFailure::Cancelled => {
                send_request_error(ctx, Some(req_id), CANCELLED_ERROR_CODE, "Cancelled");
                return false;
            }
            RequestFailure::Shutdown => {
                runtime.drop_models();
                let _ = transition(ctx, current_state, AdapterState::HALT);
                return true;
            }
            RequestFailure::Message(_) => {}
        }
    }
    if let Err(e) = transition(ctx, current_state, AdapterState::BUSY) {
        send_request_error(
            ctx,
            Some(req_id),
            409,
            format!("Failed to transition to BUSY: {}", e),
        );
        return false;
    }

    match execute_request_audio(ctx, runtime, req_id, audio, meta) {
        Ok((text, lang)) => {
            if let Err(e) = send_adapter(
                ctx,
                &AdapterMsg::ResponseText {
                    req_id,
                    text,
                    meta: Some(json!({ "language": lang })),
                    flags: FLAG_STREAM_END,
                },
            ) {
                eprintln!(
                    "[tinyasr:{}] failed to send RequestAudio response: {}",
                    ctx.name, e
                );
            }
            let _ = transition(ctx, current_state, AdapterState::IDLE);
            false
        }
        Err(RequestFailure::Cancelled) => {
            send_request_error(ctx, Some(req_id), CANCELLED_ERROR_CODE, "Cancelled");
            let _ = transition(ctx, current_state, AdapterState::IDLE);
            false
        }
        Err(RequestFailure::Shutdown) => {
            runtime.drop_models();
            let _ = transition(ctx, current_state, AdapterState::IDLE);
            let _ = transition(ctx, current_state, AdapterState::HALT);
            true
        }
        Err(RequestFailure::Message(message)) => {
            send_request_error(ctx, Some(req_id), GENERIC_ERROR_CODE, message);
            let _ = transition(ctx, current_state, AdapterState::IDLE);
            false
        }
    }
}

struct StreamStart {
    req_id: u64,
    initial_audio: AudioFrame,
    meta: Option<Value>,
    initial_flags: u8,
}

fn run_stream(
    ctx: &WorkerContext,
    runtime: &mut AdapterRuntime,
    current_state: &mut AdapterState,
    task_rx: &Receiver<WorkerTask>,
    deferred: &mut VecDeque<WorkerTask>,
    start: StreamStart,
) -> bool {
    let StreamStart {
        req_id,
        initial_audio,
        meta,
        initial_flags,
    } = start;

    if *current_state != AdapterState::IDLE {
        send_request_error(
            ctx,
            Some(req_id),
            409,
            format!("Adapter not IDLE (state: {:?})", current_state),
        );
        return false;
    }
    if let Some(interrupt) = stream_interrupt(&ctx.flags, req_id) {
        return abort_stream(ctx, runtime, current_state, req_id, interrupt, None);
    }
    if let Err(e) = transition(ctx, current_state, AdapterState::BUSY) {
        send_request_error(
            ctx,
            Some(req_id),
            409,
            format!("Failed to transition to BUSY: {}", e),
        );
        return false;
    }

    if let Some(interrupt) = stream_interrupt(&ctx.flags, req_id) {
        return abort_stream(ctx, runtime, current_state, req_id, interrupt, None);
    }

    let initial_samples = match decode_stream_audio(&initial_audio) {
        Ok(samples) => samples,
        Err(e) => {
            send_request_error(ctx, Some(req_id), 400, e);
            let _ = transition(ctx, current_state, AdapterState::IDLE);
            return false;
        }
    };

    let lang = match meta.as_ref().and_then(|value| value.get("language")).and_then(Value::as_str) {
        Some(raw) if !raw.trim().is_empty() => match normalize_language_code(raw) {
            Ok(lang) => lang,
            Err(e) => {
                send_request_error(ctx, Some(req_id), 400, e);
                let _ = transition(ctx, current_state, AdapterState::IDLE);
                return false;
            }
        },
        _ => runtime.active_language.clone(),
    };

    if let Some(interrupt) = stream_interrupt(&ctx.flags, req_id) {
        return abort_stream(ctx, runtime, current_state, req_id, interrupt, None);
    }

    let models = match runtime.models_for_language(&lang) {
        Ok(models) => models,
        Err(e) => {
            send_request_error(ctx, Some(req_id), GENERIC_ERROR_CODE, e);
            let _ = transition(ctx, current_state, AdapterState::IDLE);
            return false;
        }
    };
    if let Some(interrupt) = stream_interrupt(&ctx.flags, req_id) {
        drop(models);
        return abort_stream(ctx, runtime, current_state, req_id, interrupt, None);
    }
    let settings = match runtime.config.as_ref() {
        Some(config) => config.settings.clone(),
        None => {
            drop(models);
            send_request_error(
                ctx,
                Some(req_id),
                GENERIC_ERROR_CODE,
                "TinyASR adapter is not initialized",
            );
            let _ = transition(ctx, current_state, AdapterState::IDLE);
            return false;
        }
    };
    let context = runtime.resolve_context(&settings, meta.as_ref());

    let mut session = match Session::new(models.as_ref(), &lang, session_options(&settings)) {
        Ok(session) => session,
        Err(e) => {
            drop(models);
            send_request_error(ctx, Some(req_id), GENERIC_ERROR_CODE, e);
            let _ = transition(ctx, current_state, AdapterState::IDLE);
            return false;
        }
    };
    apply_context(&mut session, &context);

    if !initial_samples.is_empty() {
        let events = session.push(&initial_samples);
        if let Some(interrupt) = stream_interrupt(&ctx.flags, req_id) {
            return abort_stream(ctx, runtime, current_state, req_id, interrupt, Some(session));
        }
        if let Err(e) = emit_stream_events(ctx, req_id, events) {
            eprintln!(
                "[tinyasr:{}] failed to emit stream events: {}",
                ctx.name, e
            );
            drop(session);
            drop(models);
            runtime.drop_models();
            let _ = transition(ctx, current_state, AdapterState::HALT);
            return true;
        }
    }

    if initial_flags & FLAG_STREAM_END != 0 {
        if let Some(interrupt) = stream_interrupt(&ctx.flags, req_id) {
            return abort_stream(ctx, runtime, current_state, req_id, interrupt, Some(session));
        }
        let events = session.finish();
        if let Some(interrupt) = stream_interrupt(&ctx.flags, req_id) {
            return abort_stream(ctx, runtime, current_state, req_id, interrupt, Some(session));
        }
        if let Err(e) = emit_stream_events(ctx, req_id, events) {
            eprintln!(
                "[tinyasr:{}] failed to emit final stream events: {}",
                ctx.name, e
            );
            drop(session);
            drop(models);
            runtime.drop_models();
            let _ = transition(ctx, current_state, AdapterState::HALT);
            return true;
        }
        if let Err(e) = send_response_json(
            ctx,
            req_id,
            json!({ "kind": "done" }),
            FLAG_STREAM_END,
        ) {
            eprintln!(
                "[tinyasr:{}] failed to send stream done: {}",
                ctx.name, e
            );
            drop(session);
            drop(models);
            runtime.drop_models();
            let _ = transition(ctx, current_state, AdapterState::HALT);
            return true;
        }
        drop(session);
        drop(models);
        let _ = transition(ctx, current_state, AdapterState::IDLE);
        return false;
    }

    loop {
        if let Some(interrupt) = stream_interrupt(&ctx.flags, req_id) {
            return abort_stream(ctx, runtime, current_state, req_id, interrupt, Some(session));
        }

        let task = match task_rx.recv_timeout(WORKER_POLL_INTERVAL) {
            Ok(task) => task,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                send_request_error(ctx, Some(req_id), CANCELLED_ERROR_CODE, "Cancelled");
                drop(session);
                drop(models);
                runtime.drop_models();
                let _ = transition(ctx, current_state, AdapterState::HALT);
                return true;
            }
        };

        match task {
            WorkerTask::RequestAudioStream {
                req_id: task_req_id,
                audio,
                meta: _,
                flags,
            } => {
                if task_req_id != req_id {
                    if !ctx.flags.is_canceled(task_req_id) {
                        send_request_error(
                            ctx,
                            Some(task_req_id),
                            409,
                            format!("Stream {} is already active", req_id),
                        );
                    }
                    ctx.flags.clear_cancel(task_req_id);
                    continue;
                }
                let samples = match decode_stream_audio(&audio) {
                    Ok(samples) => samples,
                    Err(e) => {
                        send_request_error(ctx, Some(req_id), 400, e);
                        drop(session);
                        drop(models);
                        let _ = transition(ctx, current_state, AdapterState::IDLE);
                        return false;
                    }
                };
                if let Some(interrupt) = stream_interrupt(&ctx.flags, req_id) {
                    return abort_stream(ctx, runtime, current_state, req_id, interrupt, Some(session));
                }
                if !samples.is_empty() {
                    let events = session.push(&samples);
                    if let Some(interrupt) = stream_interrupt(&ctx.flags, req_id) {
                        return abort_stream(ctx, runtime, current_state, req_id, interrupt, Some(session));
                    }
                    if let Err(e) = emit_stream_events(ctx, req_id, events) {
                        eprintln!(
                            "[tinyasr:{}] failed to emit stream events: {}",
                            ctx.name, e
                        );
                        drop(session);
                        drop(models);
                        runtime.drop_models();
                        let _ = transition(ctx, current_state, AdapterState::HALT);
                        return true;
                    }
                }
                if flags & FLAG_STREAM_END != 0 {
                    if let Some(interrupt) = stream_interrupt(&ctx.flags, req_id) {
                        return abort_stream(ctx, runtime, current_state, req_id, interrupt, Some(session));
                    }
                    let events = session.finish();
                    if let Some(interrupt) = stream_interrupt(&ctx.flags, req_id) {
                        return abort_stream(ctx, runtime, current_state, req_id, interrupt, Some(session));
                    }
                    if let Err(e) = emit_stream_events(ctx, req_id, events) {
                        eprintln!(
                            "[tinyasr:{}] failed to emit final stream events: {}",
                            ctx.name, e
                        );
                        drop(session);
                        drop(models);
                        runtime.drop_models();
                        let _ = transition(ctx, current_state, AdapterState::HALT);
                        return true;
                    }
                    if let Err(e) = send_response_json(
                        ctx,
                        req_id,
                        json!({ "kind": "done" }),
                        FLAG_STREAM_END,
                    ) {
                        eprintln!(
                            "[tinyasr:{}] failed to send stream done: {}",
                            ctx.name, e
                        );
                        drop(session);
                        drop(models);
                        runtime.drop_models();
                        let _ = transition(ctx, current_state, AdapterState::HALT);
                        return true;
                    }
                    drop(session);
                    drop(models);
                    let _ = transition(ctx, current_state, AdapterState::IDLE);
                    return false;
                }
            }
            other => deferred.push_back(other),
        }
    }
}

fn run_worker(ctx: WorkerContext, task_rx: Receiver<WorkerTask>) {
    let mut runtime = AdapterRuntime::new();
    let mut current_state = AdapterState::IDLE;
    let mut deferred: VecDeque<WorkerTask> = VecDeque::new();
    let mut closed_streams: VecDeque<u64> = VecDeque::new();

    loop {
        if ctx.flags.shutdown.load(Ordering::SeqCst) {
            runtime.drop_models();
            if current_state != AdapterState::HALT {
                let _ = transition(&ctx, &mut current_state, AdapterState::HALT);
            }
            break;
        }

        if ctx.flags.suspend.swap(false, Ordering::SeqCst) {
            runtime.drop_models();
            match current_state {
                AdapterState::SUSPEND => {}
                AdapterState::IDLE => {
                    let _ = transition(&ctx, &mut current_state, AdapterState::SUSPEND);
                }
                AdapterState::BUSY => {
                    let _ = transition(&ctx, &mut current_state, AdapterState::IDLE);
                    let _ = transition(&ctx, &mut current_state, AdapterState::SUSPEND);
                }
                AdapterState::LAZY => {
                    let _ = transition(&ctx, &mut current_state, AdapterState::IDLE);
                    let _ = transition(&ctx, &mut current_state, AdapterState::SUSPEND);
                }
                AdapterState::HALT | AdapterState::DEAD => {}
            }
            continue;
        }

        let task = if let Some(task) = deferred.pop_front() {
            task
        } else {
            match task_rx.recv_timeout(WORKER_POLL_INTERVAL) {
                Ok(task) => task,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    runtime.drop_models();
                    if current_state != AdapterState::HALT {
                        let _ = transition(&ctx, &mut current_state, AdapterState::HALT);
                    }
                    break;
                }
            }
        };

        let should_stop = match task {
            WorkerTask::Init { config } => {
                match TinyAsrConfig::parse_init_config(&config) {
                    Ok(parsed) => {
                        let errors = runtime.configure(parsed);
                        for error in errors {
                            eprintln!("[tinyasr:{}] {}", ctx.name, error);
                        }
                    }
                    Err(e) => {
                        send_request_error(
                            &ctx,
                            None,
                            GENERIC_ERROR_CODE,
                            format!("invalid tinyasr config: {}", e),
                        );
                    }
                }
                false
            }
            WorkerTask::Ping => {
                if current_state == AdapterState::IDLE {
                    let _ = transition(&ctx, &mut current_state, AdapterState::BUSY);
                    if let Err(e) = send_adapter(
                        &ctx,
                        &AdapterMsg::Pong {
                            name: ctx.name.clone(),
                        },
                    ) {
                        eprintln!("[tinyasr:{}] failed to send Pong: {}", ctx.name, e);
                    }
                    let _ = transition(&ctx, &mut current_state, AdapterState::IDLE);
                } else if let Err(e) = send_adapter(
                    &ctx,
                    &AdapterMsg::Pong {
                        name: ctx.name.clone(),
                    },
                ) {
                    eprintln!("[tinyasr:{}] failed to send Pong: {}", ctx.name, e);
                }
                false
            }
            WorkerTask::Resume => {
                if current_state == AdapterState::SUSPEND {
                    let _ = transition(&ctx, &mut current_state, AdapterState::IDLE);
                    let should_preload = runtime
                        .config
                        .as_ref()
                        .map(|config| config.settings.preload)
                        .unwrap_or(false);
                    if should_preload {
                        let loaded = runtime.loaded_languages.clone();
                        for lang in loaded {
                            if let Err(e) = runtime.ensure_handle_for_language(&lang) {
                                eprintln!(
                                    "[tinyasr:{}] failed to reload language '{}' on resume: {}",
                                    ctx.name, lang, e
                                );
                            }
                        }
                    }
                }
                false
            }
            WorkerTask::RequestJson { req_id, payload } => {
                let stop =
                    handle_control(&ctx, &mut runtime, &mut current_state, req_id, &payload);
                ctx.flags.clear_cancel(req_id);
                stop
            }
            WorkerTask::RequestAudio {
                req_id,
                audio,
                meta,
            } => {
                let stop = handle_request_audio(
                    &ctx,
                    &mut runtime,
                    &mut current_state,
                    req_id,
                    &audio,
                    meta.as_ref(),
                );
                ctx.flags.clear_cancel(req_id);
                stop
            }
            WorkerTask::RequestAudioStream {
                req_id,
                audio,
                meta,
                flags,
            } => {
                if closed_streams.contains(&req_id) {
                    ctx.flags.clear_cancel(req_id);
                    false
                } else if ctx.flags.is_canceled(req_id) {
                    send_request_error(&ctx, Some(req_id), CANCELLED_ERROR_CODE, "Cancelled");
                    ctx.flags.clear_cancel(req_id);
                    mark_closed_stream(&mut closed_streams, req_id);
                    false
                } else if current_state != AdapterState::IDLE {
                    send_request_error(
                        &ctx,
                        Some(req_id),
                        409,
                        format!("Adapter not IDLE (state: {:?})", current_state),
                    );
                    ctx.flags.clear_cancel(req_id);
                    mark_closed_stream(&mut closed_streams, req_id);
                    false
                } else {
                    let stop = run_stream(
                        &ctx,
                        &mut runtime,
                        &mut current_state,
                        &task_rx,
                        &mut deferred,
                        StreamStart {
                            req_id,
                            initial_audio: audio,
                            meta,
                            initial_flags: flags,
                        },
                    );
                    ctx.flags.clear_cancel(req_id);
                    mark_closed_stream(&mut closed_streams, req_id);
                    stop
                }
            }
            WorkerTask::Unsupported { req_id, kind } => {
                send_request_error(
                    &ctx,
                    Some(req_id),
                    400,
                    format!("Unsupported request type {} on tinyasr adapter", kind),
                );
                ctx.flags.clear_cancel(req_id);
                false
            }
        };

        if should_stop {
            runtime.drop_models();
            if current_state != AdapterState::HALT {
                let _ = transition(&ctx, &mut current_state, AdapterState::HALT);
            }
            break;
        }
    }
}

fn main() -> io::Result<()> {
    let name = adapter_id("tinyasr");
    println!("[tinyasr:{}] starting", name);

    let mut write_stream = connect_adapter_socket()?;
    let mut reader = BufReader::new(write_stream.try_clone()?);

    send_adapter_msg(
        &mut write_stream,
        &AdapterMsg::Hello {
            id: name.clone(),
            stage: AdapterStage::STT,
        },
    )?;
    send_adapter_msg(
        &mut write_stream,
        &AdapterMsg::Capabilities {
            capabilities: CAPABILITIES.iter().map(|cap| cap.to_string()).collect(),
        },
    )?;

    let mut current_state = AdapterState::LAZY;
    current_state
        .try_transition(AdapterState::IDLE)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    send_adapter_msg(
        &mut write_stream,
        &AdapterMsg::StateChanged {
            state: AdapterState::IDLE,
        },
    )?;

    let writer = Arc::new(Mutex::new(write_stream));
    let flags = Arc::new(ControlFlags::new());
    let (task_tx, task_rx) = mpsc::channel();

    let ctx = WorkerContext {
        writer: Arc::clone(&writer),
        flags: Arc::clone(&flags),
        name: name.clone(),
    };
    let worker = thread::Builder::new()
        .name("tinyasr-worker".to_string())
        .spawn(move || run_worker(ctx, task_rx))?;

    loop {
        let msg = match recv_core_msg(&mut reader) {
            Ok(Some(msg)) => msg,
            Ok(None) => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                eprintln!("[tinyasr:{}] socket read error: {}", name, e);
                break;
            }
        };

        match msg {
            CoreMsg::Init { config } => {
                if task_tx.send(WorkerTask::Init { config }).is_err() {
                    break;
                }
            }
            CoreMsg::Ping => {
                if task_tx.send(WorkerTask::Ping).is_err() {
                    break;
                }
            }
            CoreMsg::Resume => {
                if task_tx.send(WorkerTask::Resume).is_err() {
                    break;
                }
            }
            CoreMsg::Cancel { req_id } => {
                flags.cancel(req_id);
            }
            CoreMsg::Suspend => {
                flags.suspend.store(true, Ordering::SeqCst);
            }
            CoreMsg::Halt => {
                flags.shutdown.store(true, Ordering::SeqCst);
                break;
            }
            CoreMsg::RequestText { req_id, .. } => {
                if task_tx
                    .send(WorkerTask::Unsupported {
                        req_id,
                        kind: "RequestText",
                    })
                    .is_err()
                {
                    break;
                }
            }
            CoreMsg::RequestAudio { req_id, audio, meta } => {
                if task_tx
                    .send(WorkerTask::RequestAudio {
                        req_id,
                        audio,
                        meta,
                    })
                    .is_err()
                {
                    break;
                }
            }
            CoreMsg::RequestJson { req_id, payload } => {
                if task_tx
                    .send(WorkerTask::RequestJson { req_id, payload })
                    .is_err()
                {
                    break;
                }
            }
            CoreMsg::RequestAudioStream {
                req_id,
                audio,
                meta,
                flags: stream_flags,
            } => {
                if task_tx
                    .send(WorkerTask::RequestAudioStream {
                        req_id,
                        audio,
                        meta,
                        flags: stream_flags,
                    })
                    .is_err()
                {
                    break;
                }
            }
        }
    }

    flags.shutdown.store(true, Ordering::SeqCst);
    drop(task_tx);
    if let Err(e) = worker.join() {
        eprintln!("[tinyasr:{}] worker thread panicked: {:?}", name, e);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn sample_init_config(extra_models: Value, settings: Value) -> Value {
        json!({
            "settings": settings,
            "models": extra_models,
            "stt_state": {
                "active_language": "en",
                "loaded_languages": ["en"],
            },
        })
    }

    fn base_settings(preload: bool) -> Value {
        json!({
            "vad_path": "/models/tinyasr/silero_vad.onnx",
            "default_language": "en",
            "beam": 4,
            "threads": 4,
            "low_cpu": false,
            "preload": preload,
        })
    }

    fn pack(alias: &str, languages: &[&str], priority: i64, order: usize) -> PackConfig {
        PackConfig {
            alias: alias.to_string(),
            path: PathBuf::from(format!("/models/{}.tzf", alias)),
            languages: languages.iter().map(|lang| lang.to_string()).collect(),
            priority,
            order,
        }
    }

    #[test]
    fn settings_defaults_and_validation() {
        let defaults = TinyAsrSettings::default();
        assert_eq!(defaults.vad_path, "");
        assert_eq!(defaults.default_language, "en");
        assert_eq!(defaults.beam, 4);
        assert_eq!(defaults.threads, 4);
        assert!(!defaults.low_cpu);
        assert_eq!(defaults.para_path, None);
        assert_eq!(defaults.lid_path, None);
        assert_eq!(defaults.context_title, None);
        assert_eq!(defaults.context_description, None);
        assert_eq!(defaults.context_caption, None);
        assert!(defaults.context_phrases.is_empty());
        assert_eq!(defaults.context_score, None);
        assert!(defaults.preload);

        let missing_vad = TinyAsrSettings {
            vad_path: "   ".to_string(),
            ..Default::default()
        };
        assert!(missing_vad.validate().is_err());

        let zero_beam = TinyAsrSettings {
            vad_path: "/vad.onnx".to_string(),
            beam: 0,
            ..Default::default()
        };
        assert!(zero_beam.validate().is_err());

        let parsed = TinyAsrSettings {
            vad_path: " /vad.onnx ".to_string(),
            para_path: Some(" /tinypar.tpar ".to_string()),
            lid_path: Some(" ".to_string()),
            default_language: " EN ".to_string(),
            beam: 2,
            threads: 6,
            low_cpu: true,
            context_title: Some("  Voicy  ".to_string()),
            context_description: None,
            context_caption: Some(" caption ".to_string()),
            vocab_path: None,
            context_phrases: vec![
                " nvim ".to_string(),
                "".to_string(),
                "tmux".to_string(),
                "nvim".to_string(),
            ],
            context_score: Some(1.5),
            preload: false,
        }
        .validate()
        .unwrap();
        assert_eq!(parsed.vad_path, "/vad.onnx");
        assert_eq!(parsed.para_path.as_deref(), Some("/tinypar.tpar"));
        assert_eq!(parsed.lid_path, None);
        assert_eq!(parsed.default_language, "en");
        assert_eq!(parsed.beam, 2);
        assert_eq!(parsed.threads, 6);
        assert!(parsed.low_cpu);
        assert_eq!(parsed.context_title.as_deref(), Some("Voicy"));
        assert_eq!(parsed.context_caption.as_deref(), Some("caption"));
        assert_eq!(parsed.context_phrases, vec!["nvim", "tmux"]);
        assert_eq!(parsed.context_score, Some(1.5));
        assert!(!parsed.preload);
    }

    #[test]
    fn context_phrases_are_resolved_from_meta_or_settings() {
        let settings = TinyAsrSettings {
            vad_path: "/vad.onnx".to_string(),
            context_title: Some("Project".to_string()),
            context_phrases: vec!["nvim".to_string(), "tmux".to_string()],
            context_score: Some(1.4),
            ..Default::default()
        };

        let resolved = resolve_context(&settings, None, None);
        assert_eq!(resolved.phrases, vec!["nvim", "tmux"]);
        assert_eq!(resolved.score, 1.4);

        let vocab_phrases = vec!["voicy".to_string(), "tinyasr".to_string()];
        let resolved = resolve_context(&settings, Some((&vocab_phrases, Some(1.3))), None);
        assert_eq!(resolved.phrases, vec!["voicy", "tinyasr"]);
        assert_eq!(resolved.score, 1.3);

        let meta = json!({
            "context_phrases": [" quaternions ", "nvim", "NVIM"],
            "context_score": 1.8,
        });
        let resolved = resolve_context(&settings, Some((&vocab_phrases, Some(1.3))), Some(&meta));
        assert_eq!(resolved.phrases, vec!["quaternions", "nvim"]);
        assert_eq!(resolved.score, 1.8);

        let empty_meta = json!({ "context_phrases": [] });
        let resolved = resolve_context(&settings, None, Some(&empty_meta));
        assert_eq!(resolved.phrases, vec!["nvim", "tmux"]);
    }

    #[test]
    fn normalize_context_phrases_deduplicates_case_insensitively() {
        let deduped = normalize_context_phrases(vec![
            " Voicy ".to_string(),
            "voicy".to_string(),
            "VOICY".to_string(),
            "".to_string(),
            "hyprctl".to_string(),
            "Hyprctl".to_string(),
        ]);
        assert_eq!(deduped, vec!["Voicy", "hyprctl"]);
    }

    #[test]
    fn parse_vocab_toml_supports_groups_flat_phrases_and_comments() {
        let grouped = r#"
# comment line
score = 1.3

[groups]
core = ["voicy", "tinyasr", "VOICY"]
empty = []
linux = ["hyprctl", "pacman"]
"#;
        let (phrases, score) = parse_vocab_toml(grouped).unwrap();
        assert_eq!(score, Some(1.3));
        assert_eq!(phrases, vec!["voicy", "tinyasr", "hyprctl", "pacman"]);

        let flat = r#"
phrases = ["toml", "YAML", "yaml"]
"#;
        let (phrases, score) = parse_vocab_toml(flat).unwrap();
        assert_eq!(score, None);
        assert_eq!(phrases, vec!["toml", "YAML"]);

        let invalid_score = r#"
score = -1.0
phrases = ["voicy"]
"#;
        let (phrases, score) = parse_vocab_toml(invalid_score).unwrap();
        assert_eq!(score, None);
        assert_eq!(phrases, vec!["voicy"]);
    }

    #[test]
    fn vocab_cache_handles_missing_invalid_and_hot_reload() {
        let nanos = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_path = std::env::temp_dir().join(format!("voicy_tinyasr_vocab_{}.toml", nanos));

        let mut cache = VocabCache::default();
        cache.set_path(Some(temp_path.clone()));
        cache.reload_if_needed();
        assert!(cache.as_override().is_none());

        fs::write(&temp_path, "score = 1.25\n[groups]\ncore = [\"voicy\", \"tinyasr\"]\n")
            .unwrap();
        cache.reload_if_needed();
        assert_eq!(
            cache.as_override().map(|(p, s)| (p.to_vec(), s)),
            Some((vec!["voicy".to_string(), "tinyasr".to_string()], Some(1.25)))
        );

        // Invalid TOML keeps previous valid cached phrases without panicking.
        fs::write(&temp_path, "not valid = [toml").unwrap();
        cache.reload_if_needed();
        assert_eq!(
            cache.as_override().map(|(p, s)| (p.to_vec(), s)),
            Some((vec!["voicy".to_string(), "tinyasr".to_string()], Some(1.25)))
        );

        // Valid update reloads automatically.
        fs::write(
            &temp_path,
            "score = 1.3\n[groups]\ncore = [\"voicy\", \"sculta\", \"hyprpicker\"]\n",
        )
        .unwrap();
        cache.reload_if_needed();
        assert_eq!(
            cache.as_override().map(|(p, s)| (p.to_vec(), s)),
            Some((
                vec![
                    "voicy".to_string(),
                    "sculta".to_string(),
                    "hyprpicker".to_string()
                ],
                Some(1.3)
            ))
        );

        let _ = fs::remove_file(&temp_path);
    }

    #[test]
    fn audio_lookup_requires_loaded_language_and_does_not_mutate_state() {
        let config = sample_init_config(
            json!({
                "en-ru-uk": {
                    "path": "/models/tinyasr/en-ru-uk.tzf",
                    "languages": ["en", "ru", "uk"],
                    "priority": 10
                },
                "ja": {
                    "path": "/models/tinyasr/ja.tzf",
                    "languages": ["ja"]
                }
            }),
            base_settings(false),
        );
        let parsed = TinyAsrConfig::parse_init_config(&config).unwrap();
        let mut runtime = AdapterRuntime::new();
        runtime.configure(parsed);

        let err = match runtime.models_for_language("ja") {
            Ok(_) => panic!("expected unloaded language error"),
            Err(error) => error,
        };
        assert!(err.contains("not loaded"));
        assert_eq!(runtime.loaded_languages, vec!["en"]);

        let err = match runtime.models_for_language("ru") {
            Ok(_) => panic!("expected unloaded language error"),
            Err(error) => error,
        };
        assert!(err.contains("not loaded"));
        assert_eq!(runtime.loaded_languages, vec!["en"]);
    }

    #[test]
    fn control_flags_prune_cancelled_request_ids() {
        let flags = ControlFlags::new();
        flags.cancel(42);
        assert!(flags.is_canceled(42));
        flags.clear_cancel(42);
        assert!(!flags.is_canceled(42));
    }

    #[test]
    fn parse_init_config_reads_settings_packs_and_persisted_state() {
        let config = sample_init_config(
            json!({
                "en-ru-uk": {
                    "path": "/models/tinyasr/en-ru-uk.tzf",
                    "languages": ["EN", "ru", "uk"],
                    "priority": 10
                },
                "ja": {
                    "path": "/models/tinyasr/ja.tzf",
                    "languages": ["ja"]
                }
            }),
            base_settings(false),
        );
        let parsed = TinyAsrConfig::parse_init_config(&config).unwrap();
        assert_eq!(parsed.settings.default_language, "en");
        assert_eq!(parsed.active_language, "en");
        assert_eq!(parsed.loaded_languages, vec!["en"]);
        assert_eq!(parsed.catalog.packs.len(), 2);
        assert_eq!(parsed.catalog.resolve_index("en"), Some(0));
        assert_eq!(parsed.catalog.resolve_index("ru"), Some(0));
        assert_eq!(parsed.catalog.resolve_index("ja"), Some(1));
        assert_eq!(parsed.catalog.languages(), vec!["en", "ja", "ru", "uk"]);

        let bad_relative = sample_init_config(
            json!({
                "en": {
                    "path": "relative/en.tzf",
                    "languages": ["en"]
                }
            }),
            base_settings(false),
        );
        assert!(TinyAsrConfig::parse_init_config(&bad_relative).is_err());

        let bad_default = sample_init_config(
            json!({
                "ja": {
                    "path": "/models/tinyasr/ja.tzf",
                    "languages": ["ja"]
                }
            }),
            base_settings(false),
        );
        assert!(TinyAsrConfig::parse_init_config(&bad_default).is_err());
    }

    #[test]
    fn duplicate_language_resolution_prefers_priority_then_order() {
        let catalog = PackCatalog::new(vec![
            pack("en-es-it-pt", &["en", "es", "it", "pt"], 0, 0),
            pack("en-ru-uk", &["en", "ru", "uk"], 5, 1),
        ]);
        assert_eq!(catalog.resolve_index("en"), Some(1));
        assert_eq!(catalog.resolve_index("ru"), Some(1));
        assert_eq!(catalog.resolve_index("es"), Some(0));

        let catalog = PackCatalog::new(vec![
            pack("first", &["en"], 0, 0),
            pack("second", &["en"], 0, 1),
        ]);
        assert_eq!(catalog.resolve_index("en"), Some(0));
    }

    #[test]
    fn pack_refcounting_shares_and_releases_handles() {
        let catalog = PackCatalog::new(vec![
            pack("en-ru-uk", &["en", "ru", "uk"], 10, 0),
            pack("ja", &["ja"], 0, 1),
        ]);
        let loaded = vec!["en".to_string(), "ru".to_string()];
        let counts = catalog.pack_refcounts(&loaded);
        assert_eq!(counts.get(&0), Some(&2));
        assert_eq!(counts.len(), 1);

        let after_ru_removed = vec!["en".to_string()];
        assert_eq!(catalog.pack_refcounts(&after_ru_removed).get(&0), Some(&1));

        let after_all_removed: Vec<String> = Vec::new();
        let counts = catalog.pack_refcounts(&after_all_removed);
        assert!(!counts.contains_key(&0));

        let with_ja = vec!["en".to_string(), "ja".to_string()];
        let counts = catalog.pack_refcounts(&with_ja);
        assert_eq!(counts.get(&0), Some(&1));
        assert_eq!(counts.get(&1), Some(&1));

        let _ = fs::metadata("/nonexistent/no-model-load-in-this-test");
    }

    #[test]
    fn control_operations_return_structured_json_without_loading_models() {
        let config = sample_init_config(
            json!({
                "en-ru-uk": {
                    "path": "/models/tinyasr/en-ru-uk.tzf",
                    "languages": ["en", "ru", "uk"],
                    "priority": 10
                },
                "ja": {
                    "path": "/models/tinyasr/ja.tzf",
                    "languages": ["ja"]
                }
            }),
            base_settings(false),
        );
        let parsed = TinyAsrConfig::parse_init_config(&config).unwrap();
        let mut runtime = AdapterRuntime::new();
        runtime.configure(parsed);

        let list = runtime.control(&json!({"op": "list"}));
        assert_eq!(list["ok"], true);
        assert_eq!(list["active_language"], "en");
        assert_eq!(list["loaded_languages"], json!(["en"]));
        assert_eq!(list["loaded_packs"], json!([]));
        assert_eq!(list["languages"], json!(["en", "ja", "ru", "uk"]));

        let status = runtime.control(&json!({"op": "status"}));
        assert_eq!(status["ok"], true);
        assert_eq!(status["active_language"], "en");

        let unload_active = runtime.control(&json!({"op": "unload", "language": "en"}));
        assert_eq!(unload_active["ok"], false);
        assert!(unload_active["error"].as_str().unwrap().contains("active"));

        let unknown = runtime.control(&json!({"op": "load", "language": "de"}));
        assert_eq!(unknown["ok"], false);
        assert!(unknown["error"].as_str().unwrap().contains("not covered"));

        let missing_lang = runtime.control(&json!({"op": "use"}));
        assert_eq!(missing_lang["ok"], false);

        let unknown_op = runtime.control(&json!({"op": "nope"}));
        assert_eq!(unknown_op["ok"], false);

        let invalid_lang = runtime.control(&json!({"op": "load", "language": "en ru"}));
        assert_eq!(invalid_lang["ok"], false);
    }

    #[test]
    fn json_event_translation_matches_voicy_contract() {
        let hello = Word {
            text: "hello".to_string(),
            start: 0.25,
            end: 0.5,
            join: false,
        };
        let world = Word {
            text: "world".to_string(),
            start: 0.5,
            end: 1.0,
            join: false,
        };
        let commit = event_to_payload(Event::Commit(vec![hello.clone(), world.clone()]));
        assert_eq!(commit["kind"], "commit");
        assert_eq!(commit["text"], "hello world");
        assert_eq!(commit["words"][0]["text"], "hello");
        assert_eq!(commit["words"][0]["start"], 0.25);
        assert_eq!(commit["words"][1]["end"], 1.0);

        let replace = event_to_payload(Event::Replace(vec![hello.clone()]));
        assert_eq!(replace["kind"], "replace");
        assert_eq!(replace["text"], "hello");

        let partial = event_to_payload(Event::Partial {
            open: vec![hello],
            tail: vec![world],
        });
        assert_eq!(partial["kind"], "partial");
        assert_eq!(partial["text"], "hello world");
        assert_eq!(partial["words"].as_array().unwrap().len(), 2);

        let eou = event_to_payload(Event::Eou { at: 3.5, p: 0.75 });
        assert_eq!(eou["kind"], "eou");
        assert_eq!(eou["at"], 3.5);
        assert_eq!(eou["p"], 0.75);

        let zh1 = Word {
            text: "你".to_string(),
            start: 0.0,
            end: 0.1,
            join: false,
        };
        let zh2 = Word {
            text: "好".to_string(),
            start: 0.1,
            end: 0.2,
            join: true,
        };
        let joined = event_to_payload(Event::Commit(vec![zh1, zh2]));
        assert_eq!(joined["text"], "你好");
    }

    #[test]
    fn decode_stream_audio_requires_16k_and_downmixes() {
        let stereo = AudioFrame {
            sample_rate: 16_000,
            channels: 2,
            format: voicy_protocol::SampleFormat::F32LE,
            samples: {
                let mut bytes = Vec::new();
                bytes.extend_from_slice(&1.0f32.to_le_bytes());
                bytes.extend_from_slice(&0.0f32.to_le_bytes());
                bytes
            },
        };
        let samples = decode_stream_audio(&stereo).unwrap();
        assert_eq!(samples.len(), 1);
        assert!((samples[0] - 0.5).abs() < 1e-6);

        let wrong_rate = AudioFrame {
            sample_rate: 8_000,
            ..stereo
        };
        assert!(decode_stream_audio(&wrong_rate).is_err());
    }
}
