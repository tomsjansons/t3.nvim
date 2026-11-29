# t3z: T3 Code in Zellij, wired into the Zellij inbox

The T3 server (desktop app or `t3 up` service) stays the single source of truth, so
the phone and web clients (T3 Connect) keep working unchanged. `t3z` is one more client:

| piece | how |
|---|---|
| API | the local server's MCP endpoint (`/mcp`), the same one the `t3` CLI and T3 agents use |
| other machines | every linked environment (`t3 environment list`) through that same API |
| sign-in | `t3z login`: T3's own approval page for outside MCP clients (OAuth). Pick **Full access**, or messages to full-access threads are refused. Lasts 30 days; t3z asks again when it expires. Token in `~/.config/t3z/token` (mode 600) |
| inbox | terminal signals Zellij's attention tracker understands |

Older linked servers (e.g. 0.1.6) need workarounds,
all removed by running `t3 update` on that machine:
- they can't list all projects at once, so t3z lists top-level threads project by project;
- they don't report "waiting on background tasks / another thread" or usage limits, so t3z reads
  the end of each recently finished thread to tell (cached until the thread changes);
- a few of their threads (those with linked PRs, it seems) can't be read through the link at all;
  the board counts them in its footer.

## Build

```sh
cargo build --release          # -> target/release/t3z; link or copy it onto your PATH
ln -s ~/dev/t3-zellij/target/release/t3z ~/.local/bin/t3z
```

The Neovim plugin finds the binary at `$T3Z_BIN`, the repo's `target/release/t3z`, or `t3z` on PATH.
After rebuilding, `t3z up --fresh` rewrites the layout to point at the new binary.

## Use

```sh
t3z              # create/attach zellij session "t3"
t3z up --fresh   # restart the session (after a t3z update or layout change)
t3z up --app     # in the Zellij desktop terminal (tray, desktop notifications)
t3z up --tabs    # board tab + one tab per project (and per machine)
t3z list         # status of every thread on every machine
```

Layout (default): one tab, the **board** on the left (`--board-width 30%`), and all chats
in a **stack** on the right. Only the selected chat is expanded; the others collapse into a
single row of titles above it (`--stack-list` lists them one per line instead).
States: ◆ needs you · ! limited · ✗ failed · ✓ done · ● working · ◌ waiting · ○ idle.
Chats from linked machines are prefixed with
the machine name.

**Board**: the T3 sidebar for all machines, grouped as needs you / failed / done / working.
`j/k` move and preview that chat on the right · `Enter` jump into it to type ·
`Alt ←` / `Alt h` back to the board · `n` new thread (pick machine, project, message) ·
`o` open in browser · `s` settle (again to unsettle) · `z` snooze (1 h, 3 h, tomorrow 9:00,
Monday 9:00, or any number of hours: `2`, `1.5`, `90m`, `2d`; on a snoozed thread, unsnooze) ·
`a` show settled/snoozed/subagent threads (snoozed ones marked `zz`) · `q` quit.
New thread (`n`) runs in the board pane: pick the machine and project (type to filter, `↑↓` /
`Ctrl+P` `Ctrl+N` to move, `Esc` back a step), then write the message: paste works, `Alt+Enter` /
`Ctrl+J` for a new line, `Ctrl+O` to finish it in `$EDITOR`, `Enter` to start the thread.
Unreachable machines are listed at the bottom with the reason.
A chat opens as a pane only when you press Enter on it. The two sides stay in step:
moving the cursor shows that chat on the right (or a "not open, press Enter" card), and
switching chats on the right (clicking a title, moving focus) moves the cursor there.
Open chats are tracked by Zellij's inbox per pane; for threads without a pane, the board
raises the inbox itself when one finishes or asks for you. (`t3z board --auto` restores
auto-opening running / waiting / recently finished threads.)

**Chat pane** (default: Neovim, `t3z up --view plain` for the old terminal one): your own
Neovim with your config, split in two:

- top: the transcript as a read-only markdown buffer (render-markdown etc. apply), following
  the thread live; search, yank, folds as usual
- bottom: your reply, an ordinary buffer; **`:w` sends it** and clears it
- winbar: state (◆ ● ◌ ✓ ✗), title, machine, what the agent is doing right now

| command | |
|---|---|
| `:T3Answer` | answer the agent's question (`vim.ui.select`, so your picker) |
| `:T3Settle` | settle the thread (closes the pane, on every device) |
| `:T3Stop` | interrupt the running turn |
| `:T3Open` | open in the browser (permission approvals, diffs, attachments) |
| `:T3Verbose` | also show reasoning |
| `:T3 <thread> [env]` | open a thread in any Neovim (`set rtp^=~/dev/t3-zellij/nvim`) |
| `:T3More` | load older history above the transcript |
| `:T3Login` | sign t3z in to T3 (opens the approval page; pick Full access) |

`/answer`, `/settle`, `/stop`, `/open`, `/v` typed alone in the reply buffer and `:w` work too.

**Images and files**: in the reply buffer, **Ctrl+V** pastes a clipboard image (`wl-paste`, or
`xclip` on X11; with no image on the clipboard Ctrl+V does what it normally does). `:T3Paste`
does the same, `:T3Attach <file>` attaches any file. Each shows up as a line
`![name](/path)` in your reply: delete or move it like text. On `:w`:

- threads on this machine: uploaded as real T3 attachments (visible in the app and on the phone);
- threads on linked machines: T3 can't carry attachments over a link yet ("A launch in a linked
  environment cannot carry attachments yet"), so the file is copied over SSH to `/tmp/t3z/` on
  that machine and the message ends with `[Attached image "name" is saved at: /tmp/t3z/….png]`,
  which the agent opens with its Read tool. The SSH host is the machine's T3 name unless
  `~/.config/t3z/hosts.json` maps it: `{"my-desktop": "desktop.tailnet", "build-box": "buildbox"}`.

Pasted images are kept in `/tmp/t3z/` (here and on the remote), which is cleared on reboot.

**Images in the transcript** (kitty graphics): images you send from t3z are drawn under your
message in the transcript, for any machine (`~/.cache/t3z/images.json` remembers which local
file went with which message), as is any `![…](path)` line whose file exists here. Zellij 0.46
passes kitty graphics through but not unicode placeholders, so t3z places each image at the
screen position of blank virtual lines reserved under its line, and re-places them after
scrolls and resizes; an image only partly on screen waits until it fits. Threads on linked machines: any image line in the transcript
(an agent's `![…](/path)` or an `[Attached image … saved at: …]` note) is copied over SSH in the
background into `~/.cache/t3z/remote/` (shared connection, files up to 20 MB) and drawn when it
arrives. Images attached from
the T3 app or phone don't show: T3's API returns those messages without their attachments.
Settings: `vim.g.t3_images = false` turns it off; `vim.g.t3_cell = { 9, 19 }` is the cell size in
pixels used to keep the aspect ratio (adjust if images look squashed). `tools/kitty-test` checks
what a terminal supports.

How it's split: `nvim/lua/t3` only draws. Every Neovim talks to one t3z daemon (`t3z serve`,
started on demand, on `$XDG_RUNTIME_DIR/t3z/sock`), which keeps all the T3 logic (sign-in,
linked machines, polling, state) and speaks JSON-RPC 2.0 in JSON lines over the socket
(`crates/t3z-proto/schema/protocol.json`). Each Neovim speaks for the t3z binary it found when
it first connected (`$T3Z_BIN`, else the repo's `target/release` / `target/debug` build, else
`t3z` on `PATH`; the board's chat panes get the board's own binary) and keeps that version
while it runs. When a client of a newer build connects, it asks the older daemon to make way and
starts its own; a Neovim started before a rebuild is told to restart (the message names both
versions and the binary). Inbox signals for a board-opened chat come from the daemon as `osc`
events and go to the terminal through `nvim_ui_send` (Neovim 0.12+).

Tests: `tests/nvim/run.sh` (headless Neovim against a fake daemon, plus one end-to-end run with
the real daemon and a fake T3).

## Inbox mapping

| T3 | signal | Zellij inbox |
|---|---|---|
| turn finished | `OSC 133;D;0` + `OSC 777 notify "reply ready"` | Needs You |
| agent asks a question | `OSC 777 notify` + BEL | Needs You |
| turn failed | `OSC 133;D;1` | Failed |
| running | `OSC 133;C` + ● in pane title | (Working only if `track_commands true`) |

The chat that is expanded on screen counts as seen, so it won't raise the inbox; the
collapsed ones do. Set `T3Z_DONE=done` for green **Done** instead of Needs You
(Zellij only reports Done for turns longer than `done_threshold_secs`, default 10).

## Limits

- Permission approvals can't be answered over this API: `/open` or the phone.
- A linked machine on an older T3 server may refuse some calls ("did not match this
  version"); run `t3 update` there.
- Polling: this machine every 1s per working chat, linked machines every 3s (idle chats
  3× slower), the board every 2s / 10s.
