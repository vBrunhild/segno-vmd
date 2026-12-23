use std::collections::VecDeque;
use std::io::{ErrorKind, PipeReader, Read};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};

const TAIL_LENGTH: usize = 8192;

#[derive(Clone, Default)]
pub struct ConsoleTail(Arc<Mutex<VecDeque<u8>>>);

impl ConsoleTail {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(self.lock().make_contiguous()).into_owned()
    }

    fn push(&self, output: &[u8]) {
        let mut tail = self.lock();
        tail.extend(output);

        let excess = tail.len().saturating_sub(TAIL_LENGTH);
        tail.drain(..excess);
    }

    fn lock(&self) -> MutexGuard<'_, VecDeque<u8>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The thread always reads, or a chatty guest would block Firecracker.
pub fn drain(mut reader: PipeReader, tail: ConsoleTail) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut chunk = [0; 4096];

        loop {
            match reader.read(&mut chunk) {
                Ok(0) => return,
                Ok(count) => tail.push(&chunk[..count]),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                // The console only helps to explain a failure, so a read error does not fail the VM.
                Err(_) => return,
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn tail_of(outputs: &[&[u8]]) -> String {
        let (reader, mut writer) = std::io::pipe().unwrap();
        let tail = ConsoleTail::default();
        let thread = drain(reader, tail.clone());

        for output in outputs {
            writer.write_all(output).unwrap();
        }
        drop(writer);
        thread.join().unwrap();

        tail.text()
    }

    #[test]
    fn only_the_end_is_kept() {
        let tail = tail_of(&[&vec![b'a'; 3 * TAIL_LENGTH], b"end"]);

        assert_eq!(tail.len(), TAIL_LENGTH);
        assert!(tail.ends_with("aaaend"));
    }

    #[test]
    fn a_short_output_is_kept_whole() {
        assert_eq!(tail_of(&[b"boot\xff\n"]), "boot\u{fffd}\n");
    }
}
