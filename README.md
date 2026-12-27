# AndreiOS

A second brain that compiles itself from Apple Notes, Reminders and Calendar.
Rust + Axum + SQLite; notes become Markdown files rendered as a wiki.

You keep writing where you already write:

| You write in…      | It becomes…                                                                 |
|--------------------|-----------------------------------------------------------------------------|
| **Apple Notes**, folder `AndreiOS/` | wiki articles (Markdown), project notes, library titles, checklist tasks |
| **Reminders**      | tasks; a tag like `#HudAgents` puts it on that project's board, `#Admin` / `#Health` in that area |
| **Calendar**       | today's appointments                                                        |

## Folder conventions (Apple Notes)

```
AndreiOS/
  Learning/<topic>/…        wiki articles; topics become categories ("Rust")
  Projects/<project>/…      one project per folder (nested folders = sub-projects)
  Health/  Resources/  Admin/
  Interests/Books|Movies|TV Shows/
        one note per title  → library item (write "Score: 8/10" or "Status: reading" in it)
        a list note: title contains Books / Movies / Films / Shows / Series
                            ("Favourite Christmas Movies") → one item per line or link
    Interests/Movies/Christmas/
        everything inside   → the row "Christmas Movies" (a list note there can be titled just "Movies")
```

Library rows: Continue, My list (to-watch / to-read), one row per collection
(a subfolder, or a list note with a descriptive title), then the rest by kind.
A title is one item however many lists mention it; adding a title that is
already there opens it.

Notes outside the `AndreiOS` folder are ignored (change with `ANDREIOS_NOTES_ROOT`).

## What it does

- **Dashboard**: greeting, today's tasks (due today, overdue, in the weekday
  Reminders list for today, or in progress), today's appointments, current
  learning focus, link to the wiki.
- **Tasks**: one table, many views — dashboard, per-project Kanban (drag and
  drop), the Tasks table with filters (a project includes its sub-projects),
  area pages. Edits made in the app stick
  until you edit the same item at the source. Completing a task that came from
  Reminders also completes it in Reminders (the only thing ever written back).
- **Projects**: a Kanban board with a backlog, sprints and progress charts, the
  project's own notes, and related notes from Learning / Resources / Admin
  (linked, mentioning the project, or pinned). See below.
- **Focus timer** (`F`): pomodoros on any task, or without one. See below.
- **Expenses**: upload an Excel or CSV file and see what each category costs per
  month, what is above your usual, and where you can save. See below.
- **Wiki**: Wikipedia-style articles with contents box, infobox, "what links
  here", categories, wanted pages, full-text search (`/`). Links come from
  `[[Wiki links]]` and automatically from mentions of other articles' titles.
  Native Apple Notes tables, checklists, headings, code blocks and the literal
  Markdown you typed (backticks, `**bold**`) are rendered properly.
- **Library**: Netflix-style shelves; IMDB-style title pages with your score,
  your summary, synopsis, credits. Metadata from TMDB (films, TV) and Open
  Library (books); posters are cached locally.
- **Voice notes**: audio recordings in notes get a player and a transcript, and
  search finds what is said in them. Whisper writes it, in-process on the GPU.
  Until it has, Apple's own transcript is shown.
- **Assistant** (`⌘J`, or `V` to speak): talk to your second brain with a model
  that runs on this Mac. See below.
- **Notes written here**: "New note" in the wiki, or ask the assistant. They are
  Markdown files owned by AndreiOS (`app-notes/`); Apple Notes is never written to.

Keyboard: `⌘K` or `/` search and commands, `⌘J` assistant, `N` new task, `F`
focus timer, `V` speak to the assistant. On a board: arrows walk between cards, `Shift` + arrows carry the
card, `Enter` opens it, `F` starts the timer on it.

## Boards

A board belongs to a top-level project; its sub-projects are on it too.

- **Columns**: add, rename, reorder (drag the title), limit. Each one stands for
  to do, doing or done, and that is what the rest of the app and Reminders see.
  So a "Review" column can mean doing, and dropping a card on any column that
  means done completes it, in Reminders too. A column that holds cards cannot
  change its meaning, because that would complete or reopen all of them.
- **Cards**: labels, checklist, comments, due date, points, "blocked by", a history
  of moves, copy, archive. Changes save themselves.
- **Files**: drop them on a card, paste with `⌘V`, or choose them in the open card.
  Drop a picture on a column, or paste it anywhere, to start a new card with it.
  The first picture is shown on the card; click it to look at it large. HEIC
  photos and the first page of PDFs get a preview too. At most 250 MB per file.
- **Backlog**: drag cards into sprints, type points, start and finish sprints.
  What is unfinished goes to the next sprint or back to the backlog.
- **Progress**: burndown, cards finished per week, points per sprint, and the time
  from started to done.

A "done" column shows the 40 cards finished last, with a link to the others.

## Focus timer

25 minutes of focus, 5 of break, and 15 after every fourth session; change it
under "Settings". Start it from a card, a task row, the open card, or the button
beside the assistant.

- The server keeps the time, so it goes on when you change page or close the
  window. When time is up macOS shows a banner and plays a sound.
- The break starts by itself; the next session waits for you.
- **Outside the browser**: when no AndreiOS page has the focus, the timer floats
  above your other apps, on every desktop and beside full-screen windows. Drag it
  anywhere; it remembers the place. Its button pauses, goes on or skips the break;
  point at it for the cross (hide until you have been back in AndreiOS) and stop.
  It never takes the keyboard from what you are doing. Switch it off under
  "Settings". Needs macOS 26 or later.
- **Time per task**: every second on a task counts, also when you stop early and
  start again later. Its card, its row and the open card show the total, "1 h
  12 min", and "2/4" after it if you planned four sessions. Choosing another task
  in the middle of a session leaves the time so far with the first one.

If no banner appears, allow notifications for Script Editor in System Settings →
Notifications: macOS sends it in that name.

## Expenses

Drop a file on the page (xlsx, xls, xlsb, ods, csv). Three layouts are understood,
with headings in English, Romanian or German:

- one payment per row: date, amount, category, and best also a description;
- categories down the side, months across the top;
- days or months down the side, categories across the top.

One sheet per month works too, and `1.234,56`, `1,234.56`, `1'234.50`, separate
debit and credit columns, and minus signs are recognised. You see what was
understood, and can correct the columns, before anything is saved. The file
itself is not kept.

- **Uploading again** adds only what is new, also when the payments come in another
  file. For a newer version of the same file you can have what is gone removed.
- **Categories** come from the file. In the app you can rename or merge them, give
  them a monthly budget, or count them as income or as a transfer. Later uploads
  keep to that.
- **Usual** is the average of up to six months before. A month that is still
  running is compared up to the same day.
- **Where you can save** lists categories well above usual or over budget,
  subscriptions that got more expensive, many small payments to one place,
  the same amount charged twice, and bank fees. It is arithmetic on your own
  payments, not a model's opinion.
- Amounts in different currencies are kept apart, never converted.

## Assistant

Start any local model server and pick a model in the panel. These are found on
their own: Ollama, LM Studio, Jan, and anything OpenAI-compatible on port 8080
or 8000 (llama.cpp, MLX, vLLM). Add others with `ANDREIOS_LLM_URLS`.

```sh
ollama pull <model>    # it needs tool calling to look things up or change them
```

Until you pick one, it uses the biggest model with tool calling that takes at
most 60% of the memory. Small models (3-4 GB) are fine for questions, but make
mistakes when changing things.

Drag the line on the panel's left edge to make it wider; double-click resets it.

It can read everything in AndreiOS: notes with what is said in their recordings,
pictures (with a model that sees), tasks with their checklist, comments, history
and text files, boards and sprints, the calendar, expenses, the focus timer and
the library. It gets the list of all notes with every question. Long notes are
read in parts of 16 KB, with an outline to pick from.

It can add, change and delete tasks, move cards on a board, write its own notes,
and add or rate library titles. Every change is
listed in the chat with an **Undo**. Completing a Reminders task still completes
it in Reminders. Conversations stay in `chat.db`.

### Pictures

Add photos or screenshots to a message with the picture button, by dropping them
on the chat, or with `⌘V` in the message box: eight at most, iPhone HEIC included.
Dropped on the bar on Home, they start a new chat. Then ask about them, or say
what to do with what they show ("add these as tasks to HudAgents").

The model has to be one that sees (in Ollama: with the *vision* capability); the
app says so if it is not. The chat keeps an upright copy of 1280 pixels, without
the place it was taken, in `chat.db`, and deletes it with the chat. For the
original, put the picture on a card.

### Speaking

Press `V` anywhere, or the microphone in the message box or on Home. Then:

- `↑` or `Enter` writes down what you said and sends it;
- `■` puts it in the message box, to check or change first;
- `✕` or `Esc` throws it away.

The same Whisper model as for voice notes does this (see Transcription). The
sound goes from the browser to AndreiOS on this Mac and is not saved. Speak
English: that is all Whisper listens for, and what the assistant answers in.
One-word project names are given to Whisper, so that it spells them right. The model is
loaded while you speak and let go after three minutes without use. Browser and
macOS each ask once for the microphone; the browser asks again for another port.

## Run it

```sh
cargo run --release            # first free port from 4000, syncs every 15 min
cargo run --release -- --open  # and open it in the browser
cargo run --release -- --port 4200
cargo run --release -- sync    # one sync, then exit
cargo run --release -- transcribe [--force]
```

Port 4000 is usually taken by the background copy (below), so a second one
moves to 4001 and prints the address. With `--port` or `ANDREIOS_BIND` it uses
exactly that port, or stops with an error.

The terminal you run it from needs **Full Disk Access** (System Settings →
Privacy & Security) to read the Apple databases. The first time you tick a
Reminders task, macOS asks to let AndreiOS control Reminders.

Data lives in `~/Library/Application Support/AndreiOS/` (`andrei-os.db`,
`content/` Markdown, `app-notes/`, `files/` from cards, `media/`, `posters/`,
`chat.db`).

### Configuration (environment variables)

| Variable | Default |
|---|---|
| `ANDREIOS_DATA_DIR` | `~/Library/Application Support/AndreiOS` |
| `ANDREIOS_BIND` | first free port from `127.0.0.1:4000` |
| `ANDREIOS_TZ` | `Europe/Bucharest` |
| `ANDREIOS_SYNC_INTERVAL_MINS` | `15` (0 = off) |
| `ANDREIOS_NOTES_ROOT` | `AndreiOS` |
| `ANDREIOS_CALENDARS` | all except Birthdays, Siri suggestions, Scheduled Reminders; e.g. `Business,Life,Health & Fitness` |
| `TMDB_API_KEY` | none — get a free key at themoviedb.org (v3 key or v4 read token) |
| `ANDREIOS_NOTIFY` | `1` (0 = nothing outside the browser: no banner, sound or floating timer) |
| `ANDREIOS_LLM_URLS` | none: extra model servers, e.g. `http://127.0.0.1:9000,http://studio.local:11434` |
| `ANDREIOS_LLM_CONTEXT` | `32768` tokens (Ollama only; more context takes more memory) |
| `ANDREIOS_WHISPER_MODEL` | `<data>/models/ggml-large-v3-turbo.bin` |
| `ANDREIOS_FFMPEG_BIN` | `/opt/homebrew/bin/ffmpeg` (falls back to macOS `afconvert`) |

### Transcription

Same stack as rustscribe: `transcribe-rs` (whisper.cpp via whisper-rs) with
Metal, compiled into the binary (building needs `cmake`). Only the model file
is needed; a hard link shares rustscribe's copy without using more disk:

```sh
mkdir -p ~/Library/Application\ Support/AndreiOS/models
ln ~/dev/rustscribe/models/ggml-large-v3-turbo.bin ~/Library/Application\ Support/AndreiOS/models/
andrei-os transcribe           # what Whisper has not done yet (sync does up to 10 each run)
andrei-os transcribe --force   # all of them again
```

The first use after installing a new build takes about 7 seconds longer: macOS
prepares the GPU code for it.

### Run it in the background (launchd)

```sh
./deploy/install.sh    # again after every change of the code
```

It builds AndreiOS, installs it as `~/Applications/AndreiOS.app`, starts it on
port 4000 and at every login, and links `~/.cargo/bin/andrei-os` to it. Opening
the app shows the background copy in the browser.

The first time, it opens **Full Disk Access** in System Settings for you to add
AndreiOS (launchd processes don't inherit your terminal's permission). That
holds for later builds too: macOS remembers the app's identifier and your
signing certificate (Xcode → Settings → Accounts → Manage Certificates → Apple
Development), not the build. A build signed without it, such as a plain
`cargo install`, has no access.

Restart it with `launchctl kickstart -k gui/$(id -u)/com.andreios.server`. Logs:
`~/Library/Logs/AndreiOS.log`.
The **Sync log** page in the app shows which sources are readable.

## Security

The server only answers on localhost, refuses requests whose Host header is
not local (DNS rebinding) and only accepts same-origin requests for changes
(CSRF). Files on cards are recognised by their content, not their name; HTML and
code are shown as text, and an SVG cannot run scripts. Raw HTML inside notes and model answers is shown as text, never
executed, and a Content-Security-Policy blocks anything from other sites. Apple
databases are opened read-only. The assistant only talks to the model servers
listed above, and can only use its own fixed set of tools.

## Code map

```
src/apple/        readers for Apple's stores (read-only) + Reminders write-back
  notes/          protobuf body → Markdown, native tables (CRDT), transcripts
src/sync/         sync engine: notes → Markdown files + index, reminders → tasks,
                  calendar → events, library metadata, whisper transcription
src/service/      changes to tasks, boards, files, the timer, notes, library and
                  expenses, shared by the API and the assistant
src/expenses/     spreadsheets → payments (table, detect), and the monthly report
src/assistant/    model servers, tools, the conversation loop, chat history, speech
src/widget.rs     the floating timer: AppKit, in a process of its own that the
                  server starts (`andrei-os widget`) and talks to over a pipe
src/render.rs     Markdown → HTML (wiki links, auto-links, TOC, audio players)
src/web/          Axum routes, pages (Askama templates), JSON API
templates/ static/ migrations/ migrations_chat/
docs/apple-formats.md   the verified Apple storage formats
```

Tests: `cargo test`. Verification against real Notes data (kept outside the
repo because it is personal): `ANDREIOS_FIXTURES=<dir> cargo test --test apple_fixtures`.

The `index.html`, `project.html`, `wiki.html`, `library.html` and `assets/`
files are the original static design POC.
