# Kept notes

The main agent can keep notes during a session, for example "tear the staging server down when
the last build is done". A handover or Claude Code compaction can lose what the agent was told,
so Arko restores the notes automatically. Arko saves them in `kept-notes.json` in the session
folder and restores them when you resume.

The agent adds a note with `keep_note` and removes it with `forget_note`. To update a note in
place, it passes the note number as `replaces` to `keep_note`. This keeps a running status in a
single note.

A note can go to the main agent, specific workers by ID (`r1`) or every worker. The main agent
sees all notes, so `lead, r1` and `r1` have the same effect.

| Agent | Gets its notes |
|---|---|
| Main agent | In the first message of each conversation, and again after a handover, after a compaction and when the session goes back to a conversation (`/resume N`, `arko -c`) |
| Worker | In its first message, as they are kept while it runs, and again after its own handover or compaction |

Notes can total up to 16 KB. A replacement counts at its new size. If a note would exceed the
limit, Arko rejects it and lists the number, size, and age of each note so the agent can replace
or remove one. Arko delivers long lists in successive parts if a working agent can't receive
them all at once. A long note may span several parts.

`/notes` lists the notes. `/notes remove N` deletes one and sends a one-line notice to the main
agent and the running workers it addressed. Agents that already read it retain the text until
their next handover or compaction, when they receive the current list.

If the main agent forgets a note, the same notice goes to the affected workers. If it replaces a
note, running workers in either the old or new audience receive their lists again.

An app can read and edit notes with `arko::kept_notes::KeptNotes`. This changes only the files
in the session folder. To remove a note from a running session, send `/notes remove N` as the
terminal does.
