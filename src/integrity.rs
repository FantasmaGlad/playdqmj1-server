use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};

use crate::error::ServerError;

#[derive(Debug, Default)]
pub(crate) struct Integrity(AtomicBool);

impl Integrity {
    pub(crate) fn lock<'m, T>(
        &self,
        mutex: &'m Mutex<T>,
    ) -> Result<MutexGuard<'m, T>, ServerError> {
        mutex.lock().map_err(|_| {
            if !self.0.swap(true, Ordering::Relaxed) {
                tracing::error!("shared state abandoned by a panic, the server must be restarted");
            }
            ServerError::LockPoisoned
        })
    }

    pub(crate) fn is_lost(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
pub(crate) fn abandon<T: Send>(mutex: &Mutex<T>) {
    std::thread::scope(|scope| {
        let holder = scope.spawn(|| {
            let _held = mutex.lock();
            std::panic::resume_unwind(Box::new("abandoned"))
        });
        let ended: std::thread::Result<()> = holder.join();
        assert!(ended.is_err());
    });
}

#[cfg(test)]
pub(crate) fn journal_of(run: impl FnOnce()) -> String {
    let (sender, lines) = std::sync::mpsc::channel();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || Line(sender.clone()))
        .finish();
    tracing::subscriber::with_default(subscriber, run);
    lines.try_iter().collect()
}

#[cfg(test)]
struct Line(std::sync::mpsc::Sender<String>);

#[cfg(test)]
impl std::io::Write for Line {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let text = String::from_utf8_lossy(bytes).into_owned();
        self.0.send(text).map_err(std::io::Error::other)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_state_abandoned_by_a_panic_is_reported_once() {
        let (integrity, sound, abandoned) = (Integrity::default(), Mutex::new(1), Mutex::new(2));
        abandon(&abandoned);
        let text = journal_of(|| {
            assert!(integrity.lock(&sound).is_ok());
            assert!(!integrity.is_lost());
            for _ in 0..3 {
                let refused = integrity.lock(&abandoned);
                assert!(matches!(refused, Err(ServerError::LockPoisoned)));
            }
        });
        assert!(integrity.is_lost());
        assert_eq!(text.matches("abandoned by a panic").count(), 1, "{text}");
    }
}
