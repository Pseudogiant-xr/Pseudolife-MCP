### Fixed (2027-01-01 — Google models in T3 Code get the memory tools)

- T3 Code brings its own copy of Google Antigravity. Whoever never opened
  Antigravity itself got no memory in those sessions, and nothing said so. The
  installers now find that copy once it has started in T3 Code, and set its
  entry up as for any other app. (#2752)
- With that entry, T3 Code writes no thread titles or commit messages with a
  Google model any more. Whoever used one for them chooses another in T3 Code's
  settings; the installer says so when it adds the entry.
- `pseudolife-mcp doctor` and `pseudolife-mcp update` name an Antigravity
  without a Pseudolife entry, with the command that adds it, and a settings
  file of T3 Code's own that does not take the entry over.
- When an update did not finish, `doctor` names that as the error, also when
  hooks or the extractor are missing as well.
