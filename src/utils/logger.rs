// Thread-safe leveled logging delivered only to live subscribers.
// Nothing is printed, buffered, or written to disk here; `voicy log` connects
// to the daemon and streams these lines as they happen.

use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

static SUBSCRIBERS: Mutex<Vec<Sender<String>>> = Mutex::new(Vec::new());

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Error,
    Warn,
    Info,
    Debug,
}

impl Level {
    fn label(self) -> &'static str {
        match self {
            Level::Error => "ERROR",
            Level::Warn => "WARN",
            Level::Info => "INFO",
            Level::Debug => "DEBUG",
        }
    }

    fn from_env(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "error" => Some(Level::Error),
            "warn" | "warning" => Some(Level::Warn),
            "info" => Some(Level::Info),
            "debug" | "trace" => Some(Level::Debug),
            _ => None,
        }
    }
}

fn max_level() -> Level {
    static MAX_LEVEL: OnceLock<Level> = OnceLock::new();
    *MAX_LEVEL.get_or_init(|| {
        std::env::var("VOICY_LOG")
            .ok()
            .and_then(|value| Level::from_env(&value))
            .unwrap_or(Level::Info)
    })
}

/// Registers a live log subscriber and returns the receiving end of its channel.
pub fn subscribe() -> Receiver<String> {
    let (tx, rx) = channel();
    let mut subscribers = SUBSCRIBERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    subscribers.push(tx);
    rx
}

/// Formats one line and forwards it to every connected subscriber.
pub fn log(level: Level, message: &str) {
    if level > max_level() {
        return;
    }

    let line = format!(
        "[{}] [{}] {}",
        timestamp(SystemTime::now()),
        level.label(),
        message
    );

    let mut subscribers = SUBSCRIBERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    subscribers.retain(|subscriber| subscriber.send(line.clone()).is_ok());
}

fn timestamp(now: SystemTime) -> String {
    let secs = now
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);

    let days = (secs / 86_400) as i64;
    let second_of_day = secs % 86_400;
    let hour = second_of_day / 3_600;
    let minute = (second_of_day % 3_600) / 60;
    let second = second_of_day % 60;
    let (year, month, day) = civil_from_days(days);

    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        year, month, day, hour, minute, second
    )
}

// Howard Hinnant's days-from-civil inverse: maps days since 1970-01-01 to Y/M/D.
fn civil_from_days(days: i64) -> (i64, u64, u64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };

    (year + if month <= 2 { 1 } else { 0 }, month, day)
}

#[macro_export]
macro_rules! log_error {
    ($($arg:tt)*) => {
        $crate::utils::logger::log($crate::utils::logger::Level::Error, &format!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_warn {
    ($($arg:tt)*) => {
        $crate::utils::logger::log($crate::utils::logger::Level::Warn, &format!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_info {
    ($($arg:tt)*) => {
        $crate::utils::logger::log($crate::utils::logger::Level::Info, &format!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_debug {
    ($($arg:tt)*) => {
        $crate::utils::logger::log($crate::utils::logger::Level::Debug, &format!($($arg)*))
    };
}
