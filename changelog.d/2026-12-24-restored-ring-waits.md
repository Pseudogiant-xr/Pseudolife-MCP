### Fixed (2026-12-24 — A restored backup no longer wakes a T3 Code thread for a mailbox that is not back) [#2576]

- After a database restore, a session could still start a turn in another mailbox's T3 Code thread because of an unread message in the backup, even if you had not rebound that mailbox. The notice now waits until the mailbox's own session has attached again. The mail stays. The sender's receipt says why it waits, and no longer names that thread for you to write to by hand.
