use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

static QUESTION_MODE: AtomicBool = AtomicBool::new(false);
static QUESTION_CHANNEL: OnceLock<Mutex<Option<std::sync::mpsc::Sender<u8>>>> = OnceLock::new();

fn ensure_channel() {
    let _ = QUESTION_CHANNEL.set(Mutex::new(None));
}

pub fn start_question_mode() -> std::sync::mpsc::Receiver<u8> {
    ensure_channel();
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(cell) = QUESTION_CHANNEL.get() {
        *cell.lock().unwrap() = Some(tx);
    }
    QUESTION_MODE.store(true, Ordering::SeqCst);
    rx
}

pub fn end_question_mode() {
    QUESTION_MODE.store(false, Ordering::SeqCst);
    if let Some(cell) = QUESTION_CHANNEL.get() {
        *cell.lock().unwrap() = None;
    }
}

pub fn is_question_mode() -> bool {
    QUESTION_MODE.load(Ordering::SeqCst)
}

pub fn forward_question_key(byte: u8) {
    if let Some(cell) = QUESTION_CHANNEL.get() {
        if let Some(tx) = cell.lock().unwrap().as_ref() {
            let _ = tx.send(byte);
        }
    }
}
