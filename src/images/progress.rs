use std::fmt::{self, Write as _};
use std::fs::{self, File};
use std::io::{self, IsTerminal, Write as _};
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use rustix::fs::tell;

const REFRESH: Duration = Duration::from_millis(200);
const BAR_WIDTH: usize = 20;
const CLEAR_LINE: &str = "\r\x1b[K";

#[derive(Clone, Copy)]
pub enum ProgressDisplay {
    Terminal,
    Hidden,
}

impl ProgressDisplay {
    pub fn for_stderr() -> Self {
        if io::stderr().is_terminal() {
            Self::Terminal
        } else {
            Self::Hidden
        }
    }
}

pub struct ImportProgress {
    display: ProgressDisplay,
    file_count: usize,
    files_started: usize,
}

impl ImportProgress {
    pub const fn new(display: ProgressDisplay, file_count: usize) -> Self {
        Self {
            display,
            file_count,
            files_started: 0,
        }
    }

    pub fn next_file(&mut self, name: impl fmt::Display) -> FileProgress {
        self.files_started += 1;

        FileProgress {
            display: self.display,
            label: format!("[{}/{}] {name}", self.files_started, self.file_count),
        }
    }
}

pub struct FileProgress {
    display: ProgressDisplay,
    label: String,
}

impl FileProgress {
    pub fn show_during<T>(&self, stage: Stage<'_>, work: impl FnOnce() -> T) -> T {
        match self.display {
            ProgressDisplay::Hidden => work(),
            ProgressDisplay::Terminal => self.refresh_during(stage, work),
        }
    }

    fn refresh_during<T>(&self, stage: Stage<'_>, work: impl FnOnce() -> T) -> T {
        let start = Instant::now();

        thread::scope(|scope| {
            // The end of `work` drops the sender, also after a panic. This stops the thread.
            let (_working, finished) = mpsc::channel::<()>();

            scope.spawn(move || {
                write_to_terminal(&self.line(stage, start.elapsed()));
                while finished.recv_timeout(REFRESH) == Err(RecvTimeoutError::Timeout) {
                    write_to_terminal(&self.line(stage, start.elapsed()));
                }
                write_to_terminal(CLEAR_LINE);
            });

            work()
        })
    }

    fn line(&self, stage: Stage<'_>, elapsed: Duration) -> String {
        let mut line = format!("{CLEAR_LINE}{}: {}", self.label, stage.name());

        if let Some(amount) = stage.amount() {
            // Cannot fail: the target is a string.
            write!(line, " {amount}").expect("a string accepts all text");
        }

        let seconds = elapsed.as_secs();
        write!(line, " {}:{:02}", seconds / 60, seconds % 60).expect("a string accepts all text");
        line
    }
}

fn write_to_terminal(text: &str) {
    // The import is still correct if nobody can see its progress.
    let _ = io::stderr().lock().write_all(text.as_bytes());
}

#[derive(Clone, Copy)]
pub enum Stage<'a> {
    Copy {
        source_size: u64,
        target: &'a Path,
    },
    /// The kernel does not report how much of a flush is done.
    Flush,
    /// The tool that reads the file must use the same open file, so that they share the position.
    Check {
        size: u64,
        file: &'a File,
    },
}

impl Stage<'_> {
    const fn name(self) -> &'static str {
        match self {
            Self::Copy { .. } => "copy",
            Self::Flush => "write to disk",
            Self::Check { .. } => "check",
        }
    }

    fn amount(self) -> Option<Amount> {
        match self {
            Self::Copy {
                source_size,
                target,
            } => Some(Amount {
                // The target does not exist until `cp` creates it.
                done: fs::metadata(target).map_or(0, |facts| facts.len()),
                total: source_size,
            }),
            Self::Flush => None,
            Self::Check { size, file } => Some(Amount {
                done: tell(file).unwrap_or(0),
                total: size,
            }),
        }
    }
}

struct Amount {
    done: u64,
    total: u64,
}

impl Amount {
    /// The owner of the source chooses its size, so the product can be larger than a `u64`.
    fn percent(&self) -> usize {
        let done = u128::from(self.done.min(self.total));
        let percent = done * 100 / u128::from(self.total.max(1));

        usize::try_from(percent).expect("a percentage is at most 100")
    }
}

impl fmt::Display for Amount {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let percent = self.percent();
        let bar = "#".repeat(percent * BAR_WIDTH / 100);

        write!(formatter, "[{bar:-<BAR_WIDTH$}] {percent:>3}%")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn amount(done: u64, total: u64) -> String {
        Amount { done, total }.to_string()
    }

    #[test]
    fn the_bar_shows_the_part_that_is_done() {
        assert_eq!(amount(0, 4), "[--------------------]   0%");
        assert_eq!(amount(1, 4), "[#####---------------]  25%");
        assert_eq!(amount(4, 4), "[####################] 100%");
    }

    #[test]
    fn unusual_sizes_do_not_break_the_bar() {
        assert_eq!(amount(0, 0), "[--------------------]   0%");
        assert_eq!(amount(5, 4), "[####################] 100%");
        assert_eq!(amount(u64::MAX, u64::MAX), "[####################] 100%");
    }

    #[test]
    fn the_line_names_the_file_and_the_stage() {
        let mut progress = ImportProgress::new(ProgressDisplay::Terminal, 3);
        progress.next_file("kernel");

        let line = progress
            .next_file("disk data")
            .line(Stage::Flush, Duration::from_secs(83));

        assert_eq!(line, "\r\x1b[K[2/3] disk data: write to disk 1:23");
    }

    #[test]
    fn the_check_follows_the_program_that_reads_the_file() {
        let path = std::env::temp_dir().join(format!("segno-vmd-progress-{}", std::process::id()));
        fs::write(&path, "12345678").unwrap();
        let file = File::open(&path).unwrap();

        let status = std::process::Command::new("head")
            .args(["-c", "2"])
            .stdin(file.try_clone().unwrap())
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        let check = Stage::Check {
            size: 8,
            file: &file,
        };

        assert!(status.success());
        assert!(check.amount().unwrap().done >= 2);
        fs::remove_file(path).unwrap();
    }
}
