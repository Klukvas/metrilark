//! The blocking filesystem worker may stage data immediately. It needs
//! a positive end marker to complete even when all expected bytes arrived.
use std::io::{self, Read};
use tokio::sync::mpsc;

pub(super) type Sender = mpsc::Sender<Option<Vec<u8>>>;
pub(super) struct Reader {
    queue: mpsc::Receiver<Option<Vec<u8>>>,
    current: io::Cursor<Vec<u8>>,
    complete: bool,
}

pub(super) fn pipe() -> (Sender, Reader) {
    let (sender, queue) = mpsc::channel(1);
    (
        sender,
        Reader {
            queue,
            current: io::Cursor::default(),
            complete: false,
        },
    )
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.complete || buf.is_empty() {
            return Ok(0);
        }
        loop {
            let n = self.current.read(buf)?;
            if n > 0 {
                return Ok(n);
            }
            match self.queue.blocking_recv() {
                Some(Some(chunk)) => self.current = io::Cursor::new(chunk),
                Some(None) => {
                    self.complete = true;
                    return Ok(0);
                }
                None => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "source not confirmed",
                    ));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_byte_count_without_commit_is_not_eof() {
        let (send, mut reader) = pipe();
        send.try_send(Some(vec![4, 5, 6])).unwrap();
        drop(send);
        let mut bytes = Vec::new();
        assert_eq!(
            reader.read_to_end(&mut bytes).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert_eq!(bytes, [4, 5, 6]);
    }
    #[test]
    fn positive_terminal_is_required_for_an_empty_suffix_too() {
        let (send, mut reader) = pipe();
        let mut b = [0; 2];
        send.try_send(Some(vec![8, 9, 10])).unwrap();
        assert_eq!(reader.read(&mut b).unwrap(), 2);
        assert_eq!(b, [8, 9]);
        send.try_send(None).unwrap();
        assert_eq!(reader.read(&mut b).unwrap(), 1);
        assert_eq!(b[0], 10);
        assert_eq!(reader.read(&mut b).unwrap(), 0);
    }
    #[test]
    fn the_vector_limit_is_checked_before_allocation() {
        use super::super::{JournalPos, MAX_BUFFER_BYTES, position_buffer};
        let n = (MAX_BUFFER_BYTES / 4 / size_of::<JournalPos>()) as u64;
        assert!(position_buffer(n).is_ok());
        assert!(position_buffer(n + 1).is_err());
        assert!(position_buffer(u64::MAX).is_err());
    }
}
