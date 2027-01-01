### Fixed (2027-01-01 — a dream that cannot read your notes no longer counts them as read) [#2503]

- Without a model set up, dreams marked new memories as read although nothing
  had read them, so a model added later never drew facts from them. New
  memories now wait until a model has read them. Memories that an earlier
  version marked as read stay as they are.
- If only the address or only the model name of the dream model is missing,
  `memory_dream(action="status")`, `pseudolife-mcp doctor` and the Console now
  name the missing setting. The next dream after you fill it in in the Console
  runs, without a restart unless the panel asks for one.
- A model that answers with no text, with prose or with a refusal no longer
  uses up your memories one by one. Dreams pause, the status says why and when
  the next attempt is, and all memories wait. If the same model has read
  another memory since the daemon started, a memory it keeps failing on is set
  aside and named after three attempts, as before.
