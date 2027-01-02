### Fixed (2027-01-02 — A board status a few characters too long is accepted)
- The `memory_agents` tool now takes a status, or the purpose of a lease, of up
  to 300 characters. Agents are still told to keep it to 240. Before, a status
  one character too long was refused and the agent had to send it again.
