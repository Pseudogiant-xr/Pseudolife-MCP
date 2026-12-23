//! The terminal of guided setup. Nothing reads ahead: a key nobody has looked
//! at must not be accepted or removed by an Enter (or a y) left over from an
//! earlier question, or typed while nothing was on screen yet. So every
//! question is printed first, then throws away what the terminal still holds,
//! and only then reads.
use std::{
    io::{self, IsTerminal, Write},
    time::Duration,
};

/// Between two looks at the terminal (a design choice: a person does not
/// notice it, and it costs nothing).
const LOOK: Duration = Duration::from_millis(50);

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Answer {
    /// One line, trimmed.
    Line(String),
    /// End of input: nobody is there to answer.
    Closed,
}

pub(super) fn interactive() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

/// A finished line while the command waits for something else. Dropping the
/// future reads nothing, so it can race the bank in a `select!`.
pub(super) async fn next() -> Answer {
    while !input::line_ready() {
        tokio::time::sleep(LOOK).await;
    }
    closed_late(input::take_ready()).await
}

/// Print, then forget what was typed before it could be read.
pub(super) fn say_fresh(text: &str) {
    let _ = super::super::print(text);
    let _ = io::stdout().flush();
    input::discard();
}

/// Ask, and take only what is typed after the question is on screen.
pub(super) async fn ask(question: &str) -> Answer {
    say_fresh(question);
    closed_late(input::answer().await).await
}

/// `y` or `n`, asked again until one of them comes: nothing here has a
/// harmless default. `None` at the end of input.
pub(super) async fn decide(question: &str) -> Option<bool> {
    loop {
        match ask(question).await {
            Answer::Closed => return None,
            Answer::Line(line) => match line.to_lowercase().as_str() {
                "y" | "yes" => return Some(true),
                "n" | "no" => return Some(false),
                _ => {}
            },
        }
    }
}

async fn closed_late(answer: Answer) -> Answer {
    if answer == Answer::Closed {
        // An interrupt can end the read first; let it be reported.
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    answer
}

/// A terminal in its usual line mode hands over one finished line at a time,
/// and forgets an unfinished one together with the rest.
#[cfg(unix)]
#[allow(unsafe_code)]
mod input {
    use super::{Answer, LOOK};

    pub(super) fn discard() {
        // SAFETY: a call on the process's own standard input, no memory.
        unsafe {
            libc::tcflush(libc::STDIN_FILENO, libc::TCIFLUSH);
        }
    }

    pub(super) fn line_ready() -> bool {
        let mut stdin = libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd, and a call that does not wait.
        unsafe { libc::poll(&mut stdin, 1, 0) > 0 }
    }

    /// One read, which gives what is ready and never waits for more: this
    /// thread also hears the interrupt.
    pub(super) fn take_ready() -> Answer {
        let mut line = [0u8; 4096];
        // SAFETY: a writable buffer of the length given.
        let read = unsafe { libc::read(libc::STDIN_FILENO, line.as_mut_ptr().cast(), line.len()) };
        match usize::try_from(read).map(|count| &line[..count]) {
            Ok([]) | Err(_) => Answer::Closed,
            Ok(text) if text.ends_with(b"\n") => {
                Answer::Line(String::from_utf8_lossy(text).trim().to_owned())
            }
            // Ended with Ctrl-D instead of Enter: not an answer.
            Ok(_) => Answer::Line(String::new()),
        }
    }

    pub(super) async fn answer() -> Answer {
        while !line_ready() {
            tokio::time::sleep(LOOK).await;
        }
        take_ready()
    }
}

/// A console echoes and edits a line only while somebody reads one, so a
/// question reads at once, after the flush. While the command waits for
/// something else nobody reads, and an Enter is looked for among the keys.
/// Git Bash's own window is a pipe instead, which hands over finished lines.
#[cfg(windows)]
#[allow(unsafe_code)]
mod input {
    use super::{Answer, LOOK};
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::ReadFile,
        System::{
            Console::{
                FlushConsoleInputBuffer, GetConsoleMode, GetNumberOfConsoleInputEvents,
                INPUT_RECORD, KEY_EVENT, PeekConsoleInputW,
            },
            Pipes::PeekNamedPipe,
        },
        UI::Input::KeyboardAndMouse::VK_RETURN,
    };

    fn stdin() -> HANDLE {
        std::io::stdin().as_raw_handle()
    }

    fn is_console() -> bool {
        let mut mode = 0;
        // SAFETY: the process's own standard input and one writable word.
        unsafe { GetConsoleMode(stdin(), &mut mode) != 0 }
    }

    /// Bytes a pipe holds; `None`: it is gone.
    fn piped() -> Option<u32> {
        let mut waiting = 0;
        // SAFETY: asks only for the count, into one writable word.
        let ok = unsafe {
            PeekNamedPipe(
                stdin(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                &mut waiting,
                std::ptr::null_mut(),
            )
        };
        (ok != 0).then_some(waiting)
    }

    /// One unbuffered byte: the standard library's reader would take the
    /// lines behind it as well, out of reach of `discard`.
    fn byte() -> Option<u8> {
        let (mut one, mut read) = (0u8, 0u32);
        // SAFETY: one writable byte, its count, and no overlapped read.
        let ok = unsafe { ReadFile(stdin(), &mut one, 1, &mut read, std::ptr::null_mut()) };
        (ok != 0 && read == 1).then_some(one)
    }

    fn piped_line() -> Answer {
        let mut line = Vec::new();
        loop {
            match byte() {
                Some(b'\n') => break,
                Some(byte) => line.push(byte),
                None => return Answer::Closed,
            }
        }
        Answer::Line(String::from_utf8_lossy(&line).trim().to_owned())
    }

    fn console_line() -> Answer {
        let mut line = String::new();
        match std::io::stdin().read_line(&mut line) {
            Ok(0) | Err(_) => Answer::Closed,
            Ok(_) => Answer::Line(line.trim().to_owned()),
        }
    }

    pub(super) fn discard() {
        if is_console() {
            // SAFETY: a call on the process's own console input, no memory.
            unsafe {
                FlushConsoleInputBuffer(stdin());
            }
            return;
        }
        while piped().is_some_and(|waiting| waiting > 0) && byte().is_some() {}
    }

    fn enter_pressed() -> bool {
        let mut count = 0;
        // SAFETY: one writable word.
        if unsafe { GetNumberOfConsoleInputEvents(stdin(), &mut count) } == 0 || count == 0 {
            return false;
        }
        let mut records: Vec<INPUT_RECORD> = Vec::with_capacity(count as usize);
        let mut read = 0;
        // SAFETY: room for `count` records; only the ones written are used.
        unsafe {
            if PeekConsoleInputW(stdin(), records.as_mut_ptr(), count, &mut read) == 0 {
                return false;
            }
            records.set_len(read.min(count) as usize);
        }
        records.iter().any(|record| {
            // SAFETY: the event type names the member that was written.
            u32::from(record.EventType) == KEY_EVENT
                && unsafe {
                    let key = record.Event.KeyEvent;
                    key.bKeyDown != 0
                        && (key.wVirtualKeyCode == VK_RETURN
                            || key.uChar.UnicodeChar == u16::from(b'\r'))
                }
        })
    }

    pub(super) fn line_ready() -> bool {
        if is_console() {
            enter_pressed()
        } else {
            piped() != Some(0)
        }
    }

    pub(super) fn take_ready() -> Answer {
        if is_console() {
            // Nobody echoed what came before the Enter: only the Enter counts.
            discard();
            return Answer::Line(String::new());
        }
        piped_line()
    }

    pub(super) async fn answer() -> Answer {
        if is_console() {
            // The one read in progress: every question waits for its answer,
            // and a blocked read does not hold the process's exit.
            return tokio::task::spawn_blocking(console_line)
                .await
                .unwrap_or(Answer::Closed);
        }
        while !line_ready() {
            tokio::time::sleep(LOOK).await;
        }
        piped_line()
    }
}
