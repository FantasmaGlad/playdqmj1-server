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
mod tests {
    use std::io::{self, Write};
    use std::sync::Arc;

    use super::*;

    #[derive(Clone, Default)]
    struct Journal(Arc<Mutex<Vec<u8>>>);

    impl Write for Journal {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let mut text = self.0.lock().map_err(|_| io::ErrorKind::Other)?;
            text.write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_state_abandoned_by_a_panic_is_reported_once() -> Result<(), Box<dyn std::error::Error>> {
        let journal = Journal::default();
        let written = journal.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || written.clone())
            .finish();
        let (integrity, sound, abandoned) = (Integrity::default(), Mutex::new(1), Mutex::new(2));
        abandon(&abandoned);
        tracing::subscriber::with_default(subscriber, || {
            assert!(integrity.lock(&sound).is_ok());
            assert!(!integrity.is_lost());
            for _ in 0..3 {
                let refused = integrity.lock(&abandoned);
                assert!(matches!(refused, Err(ServerError::LockPoisoned)));
            }
        });
        assert!(integrity.is_lost());
        let text = String::from_utf8(std::mem::take(&mut *journal.0.lock().map_err(|_| "log")?))?;
        assert_eq!(text.matches("abandoned by a panic").count(), 1, "{text}");
        Ok(())
    }
}
