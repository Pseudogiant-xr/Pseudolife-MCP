//! The terminal of guided setup. A key nobody has looked at must not be
//! accepted or removed by an Enter (or a y) left over from an earlier
//! question, or typed while nothing was on screen yet. So nothing reads
//! ahead, and a question has an answer only when all of this happened in this
//! order: the question was shown, what the terminal still held was thrown
//! away, and a new line was read. When one of the first two fails the
//! question was not asked, and the caller leaves everything as it is.
//!
//! Two things are out of reach. A line that was typed before the question
//! arrived and is still on its way over a slow connection counts as typed
//! after it. And Git Bash's own window keeps an unfinished line to itself
//! until Enter, so there only finished lines can be thrown away.
use std::{
    io::{self, IsTerminal, Write},
    time::Duration,
};

/// Between two looks at the terminal (a design choice: a person does not
/// notice it, and it costs nothing).
const LOOK: Duration = Duration::from_millis(50);
/// An interrupt can end the input first: its own report gets this long.
const INTERRUPT: Duration = Duration::from_millis(300);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Answer {
    /// One line, trimmed.
    Line(String),
    /// End of input: nobody is there to answer.
    Closed,
}

pub(super) fn interactive() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

/// What a terminal does for [`Terminal`]; the tests put their own in.
pub(super) trait Device {
    fn show(&mut self, text: &str) -> io::Result<()>;
    /// Throw away everything typed so far; an error when that is not certain.
    fn discard(&mut self) -> io::Result<()>;
    /// A finished line, or the end of input, if one is there. Never waits.
    fn look(&mut self) -> Option<Answer>;
    /// The next line, for as long as it takes.
    async fn answer(&mut self) -> Answer {
        loop {
            if let Some(answer) = self.look() {
                return answer;
            }
            tokio::time::sleep(LOOK).await;
        }
    }
}

pub(super) struct Terminal<D: Device = input::Stdin> {
    device: D,
    /// The end of input is told once by a terminal and stays true here.
    closed: bool,
}

impl Terminal {
    pub(super) fn new() -> Self {
        Self {
            device: input::Stdin,
            closed: false,
        }
    }
}

impl<D: Device> Terminal<D> {
    /// A finished line while the command waits for something else. It can be
    /// dropped at any point, in a `select!` beside the bank: a line is handed
    /// over in the same step it is read, and the end of input is kept.
    pub(super) async fn next(&mut self) -> Answer {
        while !self.closed {
            match self.device.look() {
                Some(Answer::Closed) => self.closed = true,
                Some(line) => return line,
                None => tokio::time::sleep(LOOK).await,
            }
        }
        tokio::time::sleep(INTERRUPT).await;
        Answer::Closed
    }

    /// Say that an Enter now means something. One pressed before that would
    /// only be early, so a terminal that cannot forget it does no harm here.
    pub(super) fn offer(&mut self, text: &str) {
        let _ = self.device.show(text).and_then(|()| self.device.discard());
    }

    /// Ask, and take only what is typed after the question is on screen. An
    /// error: it could not be asked, and nothing was answered.
    pub(super) async fn ask(&mut self, question: &str) -> io::Result<Answer> {
        if !self.closed {
            self.device.show(question)?;
            self.device.discard()?;
            match self.device.answer().await {
                Answer::Closed => self.closed = true,
                line => return Ok(line),
            }
        }
        tokio::time::sleep(INTERRUPT).await;
        Ok(Answer::Closed)
    }

    /// `y` or `n`, asked again until one of them comes: nothing here has a
    /// harmless default. `None` at the end of input.
    pub(super) async fn decide(&mut self, question: &str) -> io::Result<Option<bool>> {
        loop {
            match self.ask(question).await? {
                Answer::Closed => return Ok(None),
                Answer::Line(line) => match line.to_lowercase().as_str() {
                    "y" | "yes" => return Ok(Some(true)),
                    "n" | "no" => return Ok(Some(false)),
                    _ => {}
                },
            }
        }
    }
}

fn show(text: &str) -> io::Result<()> {
    super::super::print(text)?;
    io::stdout().flush()
}

/// A terminal in its usual line mode hands over one finished line at a time,
/// and forgets an unfinished one together with the rest.
#[cfg(unix)]
#[allow(unsafe_code)]
mod input {
    use super::{Answer, Device, show};
    use std::io;

    pub(crate) struct Stdin;

    /// `select`, because `poll` on macOS refuses the terminal device itself.
    fn ready() -> bool {
        let mut now = libc::timeval {
            tv_sec: 0,
            tv_usec: 0,
        };
        // SAFETY: a zeroed set is an empty one, descriptor 0 fits into it,
        // and a call with a zero time does not wait.
        let found = unsafe {
            let mut set: libc::fd_set = std::mem::zeroed();
            libc::FD_SET(libc::STDIN_FILENO, &mut set);
            libc::select(
                libc::STDIN_FILENO + 1,
                &mut set,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut now,
            )
        };
        // A descriptor that is gone is read, to be told so.
        found > 0 || (found < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted)
    }

    impl Device for Stdin {
        fn show(&mut self, text: &str) -> io::Result<()> {
            show(text)
        }

        fn discard(&mut self) -> io::Result<()> {
            // SAFETY: a call on the process's own standard input, no memory.
            if unsafe { libc::tcflush(libc::STDIN_FILENO, libc::TCIFLUSH) } == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        }

        /// One read, which gives what is ready and does not wait for more:
        /// this thread also hears the interrupt.
        fn look(&mut self) -> Option<Answer> {
            if !ready() {
                return None;
            }
            let mut line = [0u8; 4096];
            // SAFETY: a writable buffer of the length given.
            let read =
                unsafe { libc::read(libc::STDIN_FILENO, line.as_mut_ptr().cast(), line.len()) };
            Some(match usize::try_from(read).map(|count| &line[..count]) {
                Ok([]) | Err(_) => Answer::Closed,
                Ok(text) if text.ends_with(b"\n") => {
                    Answer::Line(String::from_utf8_lossy(text).trim().to_owned())
                }
                // Ended with Ctrl-D instead of Enter: not an answer.
                Ok(_) => Answer::Line(String::new()),
            })
        }
    }
}

/// A console echoes and edits a line only while somebody reads one, so a
/// question reads at once, after the discard. While the command waits for
/// something else nobody reads, and an Enter is looked for among the keys.
/// Git Bash's own window is a pipe instead, which hands over finished lines.
#[cfg(windows)]
#[allow(unsafe_code)]
mod input {
    use super::{Answer, Device, LOOK, show};
    use std::{fs::OpenOptions, io, os::windows::io::AsRawHandle};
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

    pub(crate) struct Stdin;

    fn stdin() -> HANDLE {
        std::io::stdin().as_raw_handle()
    }

    fn is_console() -> bool {
        let mut mode = 0;
        // SAFETY: the process's own standard input and one writable word.
        unsafe { GetConsoleMode(stdin(), &mut mode) != 0 }
    }

    /// Bytes a pipe holds.
    fn piped() -> io::Result<u32> {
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
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(waiting)
    }

    /// One unbuffered byte: the standard library's reader would take the
    /// lines behind it as well, out of reach of `discard`.
    fn byte() -> io::Result<u8> {
        let (mut one, mut read) = (0u8, 0u32);
        // SAFETY: one writable byte, its count, and no overlapped read.
        let ok = unsafe { ReadFile(stdin(), &mut one, 1, &mut read, std::ptr::null_mut()) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if read == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(one)
    }

    fn piped_line() -> Answer {
        let mut line = Vec::new();
        loop {
            match byte() {
                Ok(b'\n') => break,
                Ok(byte) => line.push(byte),
                Err(_) => return Answer::Closed,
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

    /// Throw away what the console holds, in one call that never waits. It
    /// wants the right to write, which standard input can lack, so it gets a
    /// handle of its own to the same input.
    fn clear() -> io::Result<()> {
        let input = OpenOptions::new().read(true).write(true).open("CONIN$")?;
        // SAFETY: `input` owns the handle for the length of the call.
        if unsafe { FlushConsoleInputBuffer(input.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// What the console holds, left where it is. Neither call waits.
    fn held() -> io::Result<Vec<INPUT_RECORD>> {
        let mut count = 0;
        // SAFETY: one writable word.
        if unsafe { GetNumberOfConsoleInputEvents(stdin(), &mut count) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut records: Vec<INPUT_RECORD> = Vec::with_capacity(count as usize);
        if count == 0 {
            return Ok(records);
        }
        let mut read = 0;
        // SAFETY: room for `count` records; only the ones written are used.
        unsafe {
            if PeekConsoleInputW(stdin(), records.as_mut_ptr(), count, &mut read) == 0 {
                return Err(io::Error::last_os_error());
            }
            records.set_len(read.min(count) as usize);
        }
        Ok(records)
    }

    fn is_enter(record: &INPUT_RECORD) -> bool {
        // SAFETY: the event type names the member that was written.
        u32::from(record.EventType) == KEY_EVENT
            && unsafe {
                let key = record.Event.KeyEvent;
                key.bKeyDown != 0
                    && (key.wVirtualKeyCode == VK_RETURN
                        || key.uChar.UnicodeChar == u16::from(b'\r'))
            }
    }

    impl Device for Stdin {
        fn show(&mut self, text: &str) -> io::Result<()> {
            show(text)
        }

        fn discard(&mut self) -> io::Result<()> {
            if is_console() {
                return clear();
            }
            while piped()? > 0 {
                byte()?;
            }
            Ok(())
        }

        fn look(&mut self) -> Option<Answer> {
            if !is_console() {
                return match piped() {
                    Ok(0) => None,
                    Ok(_) => Some(piped_line()),
                    Err(_) => Some(Answer::Closed),
                };
            }
            match held() {
                Ok(held) if !held.iter().any(is_enter) => None,
                // Nobody echoed what came before the Enter: only the Enter counts.
                Ok(_) if self.discard().is_ok() => Some(Answer::Line(String::new())),
                _ => Some(Answer::Closed),
            }
        }

        async fn answer(&mut self) -> Answer {
            if is_console() {
                // The one read in progress: every question waits for its
                // answer, and a blocked read does not hold the process's exit.
                return tokio::task::spawn_blocking(console_line)
                    .await
                    .unwrap_or(Answer::Closed);
            }
            loop {
                if let Some(answer) = self.look() {
                    return answer;
                }
                tokio::time::sleep(LOOK).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// A terminal that holds lines, can fail, and tells what was done to it.
    #[derive(Default)]
    struct Fake {
        held: VecDeque<Answer>,
        later: VecDeque<Answer>,
        blind: bool,
        stuck: bool,
        done: Vec<&'static str>,
    }

    impl Device for Fake {
        fn show(&mut self, _text: &str) -> io::Result<()> {
            self.done.push("show");
            if self.blind {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            Ok(())
        }
        fn discard(&mut self) -> io::Result<()> {
            self.done.push("discard");
            if self.stuck {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            self.held = std::mem::take(&mut self.later);
            Ok(())
        }
        fn look(&mut self) -> Option<Answer> {
            let answer = self.held.pop_front();
            if answer.is_some() {
                self.done.push("read");
            }
            answer
        }
    }

    fn line(text: &str) -> Answer {
        Answer::Line(text.into())
    }

    fn terminal(device: Fake) -> Terminal<Fake> {
        Terminal {
            device,
            closed: false,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_needs_the_question_shown_and_the_terminal_cleared_first() {
        let mut asked = terminal(Fake {
            held: [line("y")].into(),
            later: [line("n")].into(),
            ..Fake::default()
        });
        assert_eq!(asked.decide("Is this yours?").await.unwrap(), Some(false));
        assert_eq!(asked.device.done, ["show", "discard", "read"]);
        // Neither of the two may fail and still lead to an answer.
        for (blind, stuck) in [(true, false), (false, true)] {
            let mut asked = terminal(Fake {
                held: [line("y"), line("y")].into(),
                blind,
                stuck,
                ..Fake::default()
            });
            assert!(asked.decide("Is this yours?").await.is_err());
            assert!(!asked.device.done.contains(&"read"), "{blind} {stuck}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_end_of_input_is_kept_when_something_else_wins_the_wait() {
        let mut waiting = terminal(Fake {
            held: [Answer::Closed].into(),
            ..Fake::default()
        });
        // The bank's timer ends the wait after the end was read, before it was told.
        let early = tokio::time::timeout(INTERRUPT / 2, waiting.next()).await;
        assert!(
            early.is_err(),
            "told before an interrupt could be: {early:?}"
        );
        let told = tokio::time::timeout(INTERRUPT * 2, waiting.next()).await;
        assert_eq!(told.expect("the end of input was lost"), Answer::Closed);
        // Nobody is asked any more, whatever comes after it.
        waiting.device.held = [line("y")].into();
        assert_eq!(waiting.decide("Is this yours?").await.unwrap(), None);
        assert!(!waiting.device.done.contains(&"show"));
    }

    #[tokio::test(start_paused = true)]
    async fn enter_asks_again_and_the_end_of_input_decides_nothing() {
        let mut asked = terminal(Fake {
            later: [line(""), line("maybe")].into(),
            ..Fake::default()
        });
        // Each new question throws the rest away, so the second line is gone.
        let waited = tokio::time::timeout(LOOK * 10, asked.decide("Is this yours?")).await;
        assert!(waited.is_err(), "answered by {waited:?}");
        assert_eq!(
            asked.device.done,
            ["show", "discard", "read", "show", "discard"]
        );
        let mut asked = terminal(Fake {
            later: [Answer::Closed].into(),
            ..Fake::default()
        });
        assert_eq!(asked.decide("Is this yours?").await.unwrap(), None);
    }
}
