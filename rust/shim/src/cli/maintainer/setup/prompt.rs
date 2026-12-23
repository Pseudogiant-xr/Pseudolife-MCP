//! The terminal of guided setup. One thread reads its lines for the whole
//! run, so the command can go on watching the bank while a person may press
//! Enter, and a line typed before a question was shown never answers it: a
//! key nobody has looked at must not be accepted or removed by an Enter (or
//! a y) left over from an earlier question.
use std::{
    io::{self, IsTerminal, Write},
    time::Duration,
};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Answer {
    /// One line, trimmed.
    Line(String),
    /// End of input: nobody is there to answer.
    Closed,
}

pub(super) struct Terminal {
    lines: UnboundedReceiver<String>,
}

pub(super) fn interactive() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

impl Terminal {
    /// The reader is never joined: a blocked read must not hold process exit.
    pub(super) fn open() -> Self {
        let (send, lines) = unbounded_channel();
        std::thread::spawn(move || {
            loop {
                let mut line = String::new();
                match io::stdin().read_line(&mut line) {
                    Ok(0) | Err(_) => return,
                    Ok(_) => {
                        if send.send(line.trim().to_owned()).is_err() {
                            return;
                        }
                    }
                }
            }
        });
        Self { lines }
    }

    /// The next line, whenever it comes.
    pub(super) async fn next(&mut self) -> Answer {
        match self.lines.recv().await {
            Some(line) => Answer::Line(line),
            None => {
                // An interrupt can end the read first; let it be reported.
                tokio::time::sleep(Duration::from_millis(300)).await;
                Answer::Closed
            }
        }
    }

    /// Ask, and take only what is typed after the question is on screen.
    pub(super) async fn ask(&mut self, question: &str) -> Answer {
        while self.lines.try_recv().is_ok() {}
        let _ = super::super::print(question);
        let _ = io::stdout().flush();
        self.next().await
    }

    /// `y` or `n`, asked again until one of them comes: nothing here has a
    /// harmless default. `None` at the end of input.
    pub(super) async fn decide(&mut self, question: &str) -> Option<bool> {
        loop {
            match self.ask(question).await {
                Answer::Closed => return None,
                Answer::Line(line) => match line.to_lowercase().as_str() {
                    "y" | "yes" => return Some(true),
                    "n" | "no" => return Some(false),
                    _ => {}
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(lines: &[&str]) -> (tokio::sync::mpsc::UnboundedSender<String>, Terminal) {
        let (send, receive) = unbounded_channel();
        for line in lines {
            send.send((*line).to_owned()).unwrap();
        }
        (send, Terminal { lines: receive })
    }

    #[tokio::test]
    async fn a_line_typed_before_the_question_never_answers_it() {
        let (send, mut terminal) = typed(&["", "y"]);
        let ask = terminal.decide("Is this yours? ");
        tokio::pin!(ask);
        let early = tokio::time::timeout(Duration::from_millis(50), &mut ask).await;
        assert!(early.is_err(), "answered by an earlier line: {early:?}");
        send.send("n".into()).unwrap();
        assert_eq!(ask.await, Some(false));
    }

    #[tokio::test]
    async fn enter_asks_again_and_the_end_of_input_decides_nothing() {
        let (send, mut terminal) = typed(&[]);
        let ask = terminal.decide("Is this yours? ");
        tokio::pin!(ask);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut ask)
                .await
                .is_err()
        );
        send.send(String::new()).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut ask)
                .await
                .is_err()
        );
        drop(send);
        assert_eq!(ask.await, None);
    }
}
