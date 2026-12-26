//! Optional physical-console view of kernel printk records. PID 1 supplies
//! a read-only handle at startup. Never open a log device or run a helper
//! from a key handler. Each /dev/kmsg read returns exactly one record.

use std::collections::VecDeque;
use std::io;

use nix::errno::Errno;
use nix::fcntl::{FcntlArg, FdFlag, OFlag, fcntl};
use nix::sys::stat::{SFlag, fstat, makedev};

const ROWS: usize = 32;
const COLS: usize = 120;

#[derive(Default)]
pub struct KernelLog {
    lines: VecDeque<String>,
    sequence: Option<u64>,
    last_read: Option<std::time::Instant>,
}

impl KernelLog {
    /// Only recognize the read-only kmsg device, never consume a terminal
    /// or a caller's redirected stdin. Keep it private across exec.
    pub fn inherited() -> io::Result<Option<Self>> {
        let fd = io::stdin();
        let stat = fstat(&fd)?;
        if SFlag::from_bits_truncate(stat.st_mode) & SFlag::S_IFMT != SFlag::S_IFCHR
            || stat.st_rdev != makedev(1, 11)
        {
            return Ok(None);
        }
        fcntl(&fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))?;
        let flags = OFlag::from_bits_retain(fcntl(&fd, FcntlArg::F_GETFL)?);
        if flags.intersects(OFlag::O_WRONLY | OFlag::O_RDWR) {
            return Ok(None);
        }
        fcntl(&fd, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
        Ok(Some(Self::default()))
    }

    /// Limit the work per refresh even during a printk storm. EPIPE
    /// means the ring wrapped and the next read starts at its new head.
    pub fn refresh(&mut self, opening: bool) -> io::Result<bool> {
        if !opening
            && self
                .last_read
                .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(150))
        {
            return Ok(false);
        }
        self.last_read = Some(std::time::Instant::now());
        let before = self.sequence;
        let mut buf = [0; 8192];
        let fd = io::stdin();
        for _ in 0..256 {
            match nix::unistd::read(&fd, &mut buf) {
                Ok(0) | Err(Errno::EAGAIN) => break,
                Ok(n) => self.ingest(&buf[..n]),
                Err(Errno::EPIPE | Errno::EINTR) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(self.sequence != before)
    }

    fn ingest(&mut self, bytes: &[u8]) {
        let record = String::from_utf8_lossy(bytes);
        let Some((header, body)) = record.split_once(';') else {
            return;
        };
        let mut fields = header.split(',');
        let Some(priority) = fields.next().and_then(|s| s.parse::<u32>().ok()) else {
            return;
        };
        // LOG_KERN only. Userspace writes (including our own liveness
        // messages) must not scroll the real kernel output off the screen.
        if priority > 7 {
            return;
        }
        let Some(seq) = fields.next().and_then(|s| s.parse::<u64>().ok()) else {
            return;
        };
        let Some(us) = fields.next().and_then(|s| s.parse::<u64>().ok()) else {
            return;
        };
        // The remaining lines of the record are device metadata.
        let text = body.lines().next().unwrap_or_default();
        let mut line = format!("[{:>6}.{:03}] ", us / 1_000_000, (us / 1_000) % 1000);
        for ch in text.chars() {
            if line.len() == COLS {
                self.push(line);
                line = String::from("             ");
            }
            line.push(if ch.is_ascii_graphic() || ch == ' ' {
                ch
            } else {
                '?'
            });
        }
        self.push(line);
        self.sequence = Some(seq);
    }

    fn push(&mut self, line: String) {
        if self.lines.len() == ROWS {
            self.lines.pop_front();
        }
        self.lines.push_back(line);
    }

    pub fn text(&self) -> String {
        let mut text = String::from(
            "KERNEL LOG    /dev/kmsg                                    LIVE    Ctrl+Alt+K or Esc to close\n\n",
        );
        for line in &self.lines {
            text.push_str(line);
            text.push('\n');
        }
        if self.lines.is_empty() {
            text.push_str("Waiting for kernel messages...");
        }
        text
    }

    pub const fn sequence(&self) -> Option<u64> {
        self.sequence
    }
}

/// ARGB8888 in little-endian memory, with a cyan rule and title.
pub fn draw_panel(px: &mut [u8], w: usize, h: usize, text: &str) {
    let accent = [224, 232, 96, 255];
    let pixels = px.as_chunks_mut::<4>().0;
    pixels.fill([28, 19, 12, 239]);
    pixels[32 * w..33 * w].fill(accent);
    let mut y = 14;
    for line in text.lines() {
        let color = if y == 14 {
            accent
        } else {
            [240, 232, 216, 255]
        };
        crate::console_font::blit_str(px, w, h, 16, y, line, color);
        y += 12;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kernel_tail_wraps_and_excludes_userspace_and_device_metadata() {
        let mut log = KernelLog::default();
        log.ingest(b"6,42,1234567,-;disk ready\n SUBSYSTEM=block\n");
        log.ingest(b"14,43,1234568,-;user record\n");
        log.ingest(b"malformed");
        assert_eq!(log.sequence(), Some(42));
        assert_eq!(log.lines[0], "[     1.234] disk ready");
        log.ingest(format!("3,44,2000000,-;{}", "x".repeat(COLS * ROWS)).as_bytes());
        assert_eq!(log.lines.len(), ROWS);
        assert!(log.lines.iter().all(|l| l.len() <= COLS));
        assert!(!log.text().contains("disk ready"));
    }
}
