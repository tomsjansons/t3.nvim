# t3code-nvim rebuild: Rust backend daemon, Neovim frontend, swappable inbox, remote terminals (rev 2)

## Context

Today t3code-nvim mixes three jobs:
- `t3code-nvim board` draws a TUI and drives Zellij panes (`src/board.rs`, `src/tui.rs`, the placeholder pane and the selection file).
- Each chat is its own nvim pane, with its own `t3code-nvim bridge` process doing the polling, state, sends, SSH and images (`src/watch.rs`).
- Inbox signals come from two places: `Watcher::on_transition` and `Board::notify_unopened`. The second one emits from the board's own pane, which is visible, so Zellij treats those entries as already seen and drops them.

**Goal:** one persistent Rust daemon owns all T3 logic, and Neovim only draws. Neovim shows a thread list, a chat buffer per thread and a reply buffer per thread. The Zellij inbox keeps working with per-thread entries.

**Rev 2 adds:**
- A workspace of crates, one per subsystem. Each crate has a **pure core** (no IO, unit- and property-tested, fuzzed) and a thin **IO adapter**.
- Swappable seams. The **inbox** (Zellij today) and the **terminal backend and host** sit behind traits.
- A transport-agnostic protocol, so the same daemon service can later serve an RPC for non-nvim clients.
- Snooze reuses T3's own `snoozePresets` instead of t3code-nvim's hard-coded list.
- Remote terminals: open a terminal in a linked environment and run it in a Zellij session where every new pane or tab opens in that same environment.

## Verified facts

**Zellij 0.46.1**, tested in throwaway sessions `t3zexp1–6`, all deleted:
1. **Seen means on screen, not focused.** A notify from a visible pane never lands, focused or not. It lands from a collapsed stack pane, a hidden floating pane, or a pane in a tab that isn't active. Switching to a tab clears its visible panes.
2. **One attention slot per pane.** A second `777;notify` from the same pane overwrites the first. Per-thread entries need one pane per thread.
3. **One stack in a hidden tab holds many entries at once.** Four panes held 3× NeedsYou plus 1× Failed together.
4. **Failed and Done.** `133;D;1` gives Failed. `133;D;0` gives Done only when ≥ `done_threshold_secs` (10 s) have passed since that pane's `133;C`. NeedsYou outranks Failed. Notifies still register with no client attached.
5. **Jumps are observable.** `zellij events --type pane_focused tab_focused` streams JSON. After `go-to-next-attention`, the first `pane_focused` names the tab's previously focused pane and the jump target comes second, so debounce and take the last one.
6. **The bounce works.** `focus-pane-id <inbox-home>` then `focus-pane-id <nvim>` clears only the jumped entry, and the others stay. `mark-pane-seen -p <id>` clears one entry from outside.
7. **Adding to a stack.** `zellij run --stacked --tab-id <tab> --no-focus` adds to that tab's stack without stealing focus.
8. **A thin strip inside the T3 tab is fragile.** A stack with `size=2` was rejected, and adding to it panicked the test session's server. A percentage size worked, but `stack-panes` wouldn't join new panes into it.
9. **Pane processes outlive `kill-session`** (seen 3 times in tests). Every pane process t3code-nvim starts must exit on SIGHUP, a write error, or `getppid()==1`.
10. **A per-session `default_shell` works.** Starting a session with `zellij -c <cfg.kdl>` containing `default_shell "<wrapper>"` runs the wrapper for the first pane, `new-pane` and `new-tab`. `attach --create-background … options --default-shell` did **not** apply, so use a config file.

**T3 0.1.13** (read-only: `tools/list`, the client bundle in `~/.t3/runtime/versions/0.1.13/client/assets/`, and GETs):

11. **Snooze.**
    - `t3_thread_organize` has `snooze`/`unsnooze` with `snoozedUntil`, and t3code-nvim already calls it.
    - T3 also has a user setting `snoozePresets` (≤ 8 entries). Each entry is `{kind:"after", minutes}` or `{kind:"at", day: today|tomorrow|monday…sunday, time:"HH:MM"}`.
    - The default is `[after 60, after 180, at today 18:00, at tomorrow 09:00, at monday 09:00]`.
    - Related settings: `snoozeLimitedThreads` and `autoResumeLimitedThreads`.
    - The server keeps the snooze state, so the list and inbox should read `snoozedUntil` from the thread.
12. **Terminals are not on `/mcp`.**
    - They are WebSocket RPC on each environment's own server: `GET /ws` returns 426. Methods: `terminal.open|attach|observe|write|resize|clear|close`. Scopes: `terminal:read`, `terminal:operate`.
    - Auth goes through `/api/auth/websocket-ticket[/:use]` with a bearer token.
    - Terminals belong to a thread. `open` takes `{threadId, terminalId, cwd, worktreePath?, cols≤1000, rows≤500, env?, providerInstanceId?, stopOnSettle?}`, and `attach` adds `resume`, `restartIfNotRunning` and `maxHistoryBytes`. Writes are up to 64 KiB with bracketed-paste markers. The snapshot carries `history`, so attach replays the screen.
    - There is **no `environmentId`** in these inputs. A client talks to each environment's server directly. The phone reaches remote machines through T3 Connect (relay: `/api/connect/relay-config`, DPoP tokens), which is how it gets your real remote shell and colours without SSH.
    - Linked environments as seen by the local server are MCP-only, with `full-access`.

## Workspace layout (crates, pure vs IO)

`Cargo.toml` becomes a workspace under `crates/`. The rule: **pure crates** depend only on `serde`, `serde_json`, `chrono` (with an injected clock) and `regex`, perform no IO, and get proptest plus `cargo-fuzz` targets. **IO crates** are thin, implement traits from the pure crates, and are tested with fakes.

| crate | kind | contents (source today) |
|---|---|---|
| `t3code-nvim-model` | pure | Thread rows, `thread_state`, `tail_state`, `needs_tail`, `norm`, tags, state style/order, `request_ids`, `request_questions` (`api.rs` pure parts, `util.rs`) |
| `t3code-nvim-render` | pure | `is_final`, `is_ask`, the image paths an item names, image-map keys (drawing items moved to `nvim/lua/t3/render.lua`, protocol 2) |
| `t3code-nvim-follow` | pure | Follower state machine: `step(&mut State, ReadResult) -> (Vec<ThreadEvent>, NextRead)`; cursor, printed, running (`Watcher::poll_once`) |
| `t3code-nvim-board` | pure | List visibility, grouping, sorting, snapshot diffing, cursor-stable keys (`Board::visible`, `draw` grouping) |
| `t3code-nvim-snooze` | pure | Resolves T3 `snoozePresets` to instants (clock and timezone injected) and labels them; `parse_span` for custom input |
| `t3code-nvim-signals` | pure | Transition engine `(prev, new, ctx{seen, snoozed, done_mode}) -> Vec<Attention>`; `Attention = Working \| NeedsYou{title, body} \| Failed \| Done \| Clear`. Knows nothing about Zellij (`on_transition`, `notify_unopened`) |
| `t3code-nvim-proto` | pure | Typed `Request`/`Response`/`Event` (serde), versioning, a JSON-lines codec with a max frame size, request correlation. JSON Schema emitted with `schemars` for non-Rust clients |
| `t3code-nvim-core` | pure (sans-IO) | The daemon's brain: `Hub::handle(Input) -> Vec<Effect>`. Inputs: client requests, poll results, inbox events, timers. Effects: "call T3 tool X", "send event to client Y", "inbox.signal", "schedule poll at t". All daemon logic lives here and is fully testable |
| `t3code-nvim-lifecycle` | pure | Lifecycle event inference (settle cause etc.), resource registry types, `LifecyclePolicy` + `RulePolicy` (§10) |
| `t3code-nvim-osc` | pure | OSC/133 builders and sanitizer (`signal_*` strings) |
| `t3code-nvim-mcp` | IO | MCP streamable-HTTP client (`T3` struct) implementing `trait T3Api { call(tool, args, timeout) }`, plus `login` (`api.rs` IO parts) |
| `t3code-nvim-ops` | IO | Attachment upload, SSH copy and fetch (ControlMaster, `hosts.json`), and the image map file, behind `trait RemoteFiles` and `trait Uploads` (`send_with_files`, `fetch`, `ssh_cmd`) |
| `t3code-nvim-transport` | IO | `trait Transport` (accept → framed duplex); Unix-socket impl. Later a WS or TCP impl of the same trait |
| `t3code-nvim-inbox` | pure trait + `NullInbox` | `trait Inbox` (below) |
| `t3code-nvim-inbox-zellij` | IO | Notifier panes, inbox tab, `zellij events` watcher, bounce, mark-seen. Its pure part (pane bookkeeping, debounce, seen calculus) sits in a `core` module with tests |
| `t3code-nvim-t3rpc` | IO | T3 WebSocket RPC client: ticket, Effect-RPC framing, `terminal.*` (spike first, see §7) |
| `t3code-nvim-term` | pure trait + IO impls | `trait TerminalBackend`, `trait TermHost` (below), and the pty bridge |
| `t3code-nvim-daemon` | IO runtime | Drives `t3code-nvim-core`: threads, timers, executing effects through the traits |
| `t3code-nvim` (bin) | IO | CLI: `up`, `list`, `login`, `term`, `term-session`, and the hidden `serve`, `notify-pane`, `inbox-pane` |

The Neovim side mirrors this: `client.lua` for transport, `proto.lua` (types and validation from the JSON Schema), and UI modules that hold no T3 logic.

## 1. Process model

**Daemon: `t3code-nvim serve` (`t3code-nvim-daemon` + `t3code-nvim-core`).** std threads and mpsc, no async runtime.
- **Socket:** `$XDG_RUNTIME_DIR/t3code-nvim/sock` (0700 directory).
- **Single instance:** `flock` on `…/lock`.
- **Start on demand:** a client that finds no daemon spawns `t3code-nvim serve` detached and retries for up to 3 s.
- **Upgrades:** a version and mtime handshake lets a newer client replace an older daemon.
- **Exit:** 10 min after the last client leaves. Inbox panes count as clients.
- **Crash recovery:** clients reconnect, re-subscribe and get `reset` plus a replay. The signal baseline is persisted in `~/.cache/t3code-nvim/signals.json`, so a restart doesn't repeat signals or drop the transitions that happened while it was down.

**Inside the daemon:**
- **Env pollers:** one per environment, each with its own `T3Api` client: 2 s locally, 10 s for linked machines. Older-server tails are kept.
- **Followers:** one per subscribed thread: 1 s locally, 3 s for linked machines, 3× slower when idle. A follower keeps a backlog for replay, and every client of that thread shares it.
- **Signal engine:** a single one in `t3code-nvim-core`, routing to whichever `Inbox` impl is configured.

**Clients:**
- Neovim `main` (T3 tab) and `aux` (any other Neovim).
- Inbox pane processes.
- `cli`.
- Later, external RPC clients.

Focus requests go to `main`. Any client can report `viewing`.

**Remote and linked environments:** everything except terminals goes through the local `/mcp` with `environmentId`. Attachments and images stay on SSH (`t3code-nvim-ops`). Terminals go through `TerminalBackend` (§6).

## 2. Protocol (`t3code-nvim-proto`): one service, many transports

- **Service seam.** `t3code-nvim-core` exposes `Service::handle(ClientId, Request) -> Response` plus an event stream per client. The Unix-socket transport is one adapter.
  - A future WebSocket or TCP adapter would reuse the same types, framed as JSON-RPC 2.0: request = method + params, events = notifications. That gives a web or mobile UI, scripts, or another editor an RPC without touching the core.
  - The `schemars` JSON Schema is the contract for those clients.
- **Why a socket, not nvim RPC:** one channel for every client kind. The daemon never needs nvim `--listen` addresses, no msgpack is needed, and the bridge events carry over.
- **Envelopes:**
  - Request: `{"id":N,"cmd":…}`.
  - Reply: `{"t":"reply","id":N,"ok":…,"error"?,"code"?}`.
  - Event: `{"t":…,"key":"<env>:<thread>",…}`.
- **Commands:**
  - Session: `hello{role, version, zellij?}`.
  - List: `list.sub{all}` / `list.unsub`.
  - Thread view: `thread.open{env, thread, history}` / `thread.close`, `thread.more` (older `items`). Reasoning on or off (`/v`) is the client's own setting.
  - Messaging: `send{key, text, files}`, `stop`.
  - Organize: `settle`, `unsettle`, `snooze.presets{key}` (T3's presets resolved now, plus Unsnooze when snoozed, plus "Custom"), `snooze{key, until | preset_index | span}`, `unsnooze`.
  - Questions: `questions` / `answer{requestId, answers}`.
  - New thread: `projects{env}`, `launch{env, project, message, files?}`.
  - Seen logic: `viewing{key | null, focused}`.
  - Terminals: `term.open{env, key?, target}`.
  - Debugging and upgrades: `status`, `shutdown`.
- **Events:**
  - Reused from the bridge: `meta`, `state`, `image`, `questions`, `info`, `error`, `settled`.
  - `item{key, seq, item}`: one T3 transcript item (`id`, `type`, `status`, `text`, `title`, `truncated`, `phase`, plus the daemon's resolved `images` and `sent`); the client renders it. `transition{key, seq, state, label}`: the `──` divider. (Protocol 1's `append` of rendered lines is gone.)
  - New:
    - `threads`: snapshot sent when its hash changes.
    - `envs`: per-machine status, errors, skipped counts.
    - `reset`: clear this chat before the replay.
    - `focus{key}`: an inbox jump.
    - `osc{seq}`: to `pane` clients only.
    - `conn`: daemon status.

## 3. Neovim UI (`nvim/lua/t3/`)

**Modules:** `client.lua`, `proto.lua`, `list.lua`, `chat.lua`, `reply.lua`, `app.lua`, `ask.lua`, `image.lua` (unchanged), `init.lua`.

**List buffer `t3://threads`:**
- Groups in state order (NEEDS YOU, LIMITED, FAILED, DONE, WORKING, IDLE, plus SETTLED under `a`). Rows read `◆ title … [machine/]project · 5m`, with `zz` when snoozed, using T3's `snoozedUntil`.
- Machine errors and skipped counts appear as virt_lines at the bottom.
- The cursor stays on the same key across re-renders.

| key | action |
|---|---|
| `j` / `k` / `<C-n>` / `<C-p>` | move, skipping headers; previews the row (debounced 250 ms) |
| `<CR>` / `l` | open the thread and start insert in the reply |
| `s` | settle, or unsettle |
| `z` | `vim.ui.select` of T3's presets, plus "Unsnooze" and "Custom: hours…" (`vim.ui.input` → `snooze{span}`) |
| `a` | toggle all |
| `n` | new thread: machine, then project with `vim.ui.select`, then a `t3-new://` reply buffer; `:w` launches |
| `o` | open in the browser |
| `A` | answer |
| `S` | stop |
| `t` | terminal for this thread's environment (§6) |
| `R` | refetch |
| `g?` | help |

**Chat buffer:**
- Read-only markdown, drawn by `t3.render` from the daemon's `item` and `transition` events (it keeps them, so `/v` redraws).
- Follows the end only in windows that were already at the end.
- Winbar shows state, title, machine and detail. Kitty images as today.
- Handles `reset`.

**Reply buffer:**
- `acwrite`; `:w` sends.
- Slash commands and `![name](path)` attachment lines as in today's `on_write`. Ctrl+V pastes an image (clipboard capture stays in Lua because it needs the client's display).
- Buffers stay hidden when you switch threads, so drafts survive.

**Layout:**
- List on the left (30%). Chat on top right, reply below it (8 rows).
- An LRU of 6 followed threads; evicted threads get `thread.close`.
- `viewing` is sent on focus and buffer changes.

**Questions:** asked automatically when the focused thread turns needs_you, unless you are typing. A `focus` event for a needs_you thread opens it and then asks.

## 4. The inbox seam (`t3code-nvim-inbox`)

```rust
trait Inbox {
    fn track(&mut self, key: &ThreadKey, label: &str);        // thread may need attention (turn started)
    fn signal(&mut self, key: &ThreadKey, a: Attention);       // Working / NeedsYou / Failed / Done / Clear
    fn seen(&mut self, key: &ThreadKey);                       // user is looking at it
    fn retire(&mut self, key: &ThreadKey);                     // settled / gone / idle long enough
    fn events(&self) -> Receiver<InboxEvent>;                  // Activated(key) when the user picks an entry
    fn caps(&self) -> InboxCaps;                               // e.g. per_thread_entries, done_needs_duration
}
```

The engine decides **what** to say (pure `t3code-nvim-signals`). The inbox decides **how** to say it.

**Implementations:**
- **`ZellijInbox`** (default, fully specified below).
- **`NullInbox`** (no inbox).
- Later candidates on the same trait:
  - `DesktopInbox`: freedesktop notifications with an "Open" action that maps to `Activated` (`notify-rust`).
  - `NtfyInbox` (push to the phone), or a custom one.

`t3code-nvim.toml` (`~/.config/t3code-nvim/`) picks one or several: `inbox = ["zellij", "desktop"]`, fanned out through a `MultiInbox`.

**ZellijInbox:**
- **Layout:** a "T3" tab holding the nvim pane, plus a "T3 inbox" tab with a stack whose first pane is the home pane `t3code-nvim inbox-pane`.
- **Notifier panes:**
  - `track` creates one `t3code-nvim notify-pane <key>` pane per thread with `run --stacked --tab-id <inbox> --no-focus --close-on-exit` (facts 2, 3 and 7). It is created at turn start, so Done and Working are possible (fact 4).
  - The pane name comes from `pane_name()`.
  - The pane process connects as role `pane`, writes `osc` events to its own terminal, and exits on hangup (fact 9).
- **Signals:**
  - `signal` maps to today's sequences (`133;A/B/E/C`, `133;D;0|1`, `777;notify;T3: <title>;…`), sent to that pane.
  - It is suppressed while the thread counts as seen: viewed in a focused window, in an active tab, with an attached client, worked out from `zellij events`.
  - `seen` runs `mark-pane-seen -p` (fact 6). A visible list buffer suppresses nothing.
- **Activation:** a `pane_focused` on a notifier is debounced and the last one taken (fact 5). It emits `Activated(key)`, then bounces home and back to nvim (fact 6). The core turns `Activated` into `focus{key}` for `main`.
- **`retire`:** closes the pane on settle or archive, when the thread is gone, or after 30 min idle and seen. Panes are capped at 40.
- **Re-adoption:** after a daemon restart, existing panes are found by their `[tag]` titles.

## 5. Snooze reuses T3

- **Presets:** read `snoozePresets` from the environment's settings, falling back to T3's defaults (fact 11). `t3code-nvim-snooze` resolves each entry with T3's semantics: `after N minutes`, or `at <day> HH:MM` in local time, taking the next occurrence.
  - Open question 3: where to read the setting. The local `~/.t3/userdata/settings.json` only works for this machine, and there is no MCP settings tool.
- **Applying:** `t3_thread_organize snooze/unsnooze`.
- **Visibility:** list visibility and inbox suppression follow the thread's `snoozedUntil` from T3, mirroring T3's sidebar: hidden unless needs_you or running.
- **Limited threads:** respect `snoozeLimitedThreads` and `autoResumeLimitedThreads` instead of inventing a t3code-nvim policy. The server does that work; t3code-nvim only displays it.
- **Custom hours** (`parse_span`) remain as an extra entry that resolves to `snoozedUntil`.
- **Deleted:** `Board::snooze_menu`'s hard-coded list.

## 6. Remote terminals (`t3code-nvim-term`)

There are two seams:

```rust
trait TerminalBackend {           // where the shell runs
    fn open(&self, env: &Env, target: &TermTarget, size: Size) -> R<Box<dyn TermSession>>;
}
trait TermSession { fn read(&mut self) -> R<Chunk>; fn write(&mut self, b: &[u8]) -> R<()>; fn resize(&mut self, s: Size) -> R<()>; fn close(self) }

trait TermHost {                  // where it is shown
    fn open_session(&self, env: &Env, target: &TermTarget) -> R<()>;   // e.g. a zellij session per thread
}
```

`TermTarget` is `{thread (required), cwd, label}`. Terminals always bind to a thread (§9.5). Backends are picked per machine through `TermRoute` (§9.4).

**Backends:**
- **`T3RpcBackend`** (preferred; it is what the phone uses): `t3code-nvim-t3rpc` opens a ticketed WebSocket to the environment's server and runs `terminal.open` or `attach` (`resume: true`, history replayed), `write`, `resize`. You get your real remote shell and colours without SSH. Terminals belong to a thread (fact 12), so the default target is the thread selected in nvim, using its worktree as cwd.
- **`SshBackend`** (fallback, already used for attachments): `ssh -tt <host> 'cd <cwd>; exec $SHELL -l'`, with ControlMaster.
- **`LocalBackend`**: the local machine.

**Pty bridge (`t3code-nvim term --env E [--thread T] [--cwd D]`):**
- Raw-mode stdin goes to `write`, with bracketed paste split into chunks of 64 KiB or less. Output goes to stdout. SIGWINCH triggers `resize`.
- It exits when the session ends or on hangup (fact 9).
- Remote programs' `OSC 133` and `777` pass straight through to the hosting pane, so Zellij's attention works natively for commands in remote panes.
- OSC 7 (remote cwd) is recorded per environment, so new panes can start in the last remote directory.

**Hosts:**
- **`ZellijSessionHost`** (now): `t3code-nvim term-session <thread>` creates or attaches Zellij session `t3@<machine>-<tag>`, one per thread (§9.6).
  - It writes `~/.cache/t3code-nvim/zellij/<env>.kdl`, containing your config plus `default_shell "<wrapper>"`, and a wrapper `~/.cache/t3code-nvim/shell/<env>.sh` that runs `exec t3code-nvim term --env <id> --target-from-session`.
  - It then runs `zellij -c <that kdl> -s t3@<label>`, or `--create-background` followed by `zellij action switch-session` when called from inside Zellij.
  - Fact 10 verified that the first pane, `new-pane` and `new-tab` all run the wrapper. **So every new pane or tab in that session is a new terminal in the same remote environment.**
  - From nvim: `t` on a thread, or `:T3Term [env]`.
- **`NvimTermHost`** (future): `:terminal t3code-nvim term --env …` inside the T3 tab.
- **Later:** a `ZellijWebHost` that attaches to a `zellij web` running on the remote machine (Zellij supports `attach <url>`), if remote Zellij is ever preferred over local Zellij with remote shells.

## 7. Migration: staged commits, each one usable

1. **Workspace and pure extraction.** Create `crates/` with `t3code-nvim-model`, `t3code-nvim-render`, `t3code-nvim-follow`, `t3code-nvim-board`, `t3code-nvim-snooze`, `t3code-nvim-signals`, `t3code-nvim-osc`, `t3code-nvim-mcp` and `t3code-nvim-ops`. The existing board and bridge call them, and behaviour doesn't change. Move tests; add proptest and fuzz harnesses.
2. **Protocol, core and daemon.** Add `t3code-nvim-proto`, `t3code-nvim-core` (sans-IO hub), `t3code-nvim-transport` (Unix), `t3code-nvim-daemon` and `t3code-nvim serve`. Neovim's chat moves to the socket (`client.lua`). In this stage `osc` events still go to the chat's nvim, so the old Zellij layout keeps working with one daemon instead of N bridges.
3. **Neovim app.** List, layout, new thread, settle, snooze with T3 presets, all, questions. `:T3` works in any nvim.
4. **Inbox seam.** Add `t3code-nvim-inbox` with `ZellijInbox` (notifier panes, inbox tab, bounce, seen) and `NullInbox`. `t3code-nvim up` switches to the new layout.
5. **Terminals: spike, then build.** First a throwaway `examples/t3rpc_probe.rs`, read-only against the local server: get a ticket, `terminal.observe`, a snapshot. It answers three questions:
   - Effect-RPC framing.
   - Whether t3code-nvim's OAuth token can get a websocket ticket with `terminal:*` scopes, or whether `t3code-nvim login` must request them.
   - How to reach a *linked* environment's server from here: a direct URL or tailnet, or the relay.

   Answered in [`docs/t3rpc-findings.md`](t3rpc-findings.md) (chunk 09).

   Order: the `t3code-nvim-term` core with `SshBackend` and `LocalBackend` and `ZellijSessionHost` (one session per thread) ship first and don't wait for the spike. `T3RpcBackend` is added behind `TermRoute` once the spike succeeds.
6. **Delete legacy code:** `board.rs` TUI, `tui.rs`, placeholder, selection file, `prompt_*`, the `bridge`/`watch` plain view, `rustyline`, the `up --tabs/--view/--stack-list/--board-width` flags, and the Python `t3code-nvim` plus `__pycache__`. Rewrite the README.

**Kept CLI:**
- `up` (`--app`, `--fresh`, `--write-layout`), `list` (direct, no daemon needed), `login`.
- New: `term`, `term-session [--prune]`.
- Hidden: `serve`, `notify-pane`, `inbox-pane`.

## 8. Test strategy

**Pure crates:**
- Table tests plus proptest:
  - `thread_state`: totality; `pendingRequestCount > 0` always gives needs_you; `waiting` is never needs_you.
  - `t3code-nvim-signals`: no NeedsYou while seen; at most one TurnEnd per run id; short turns that finish between two polls.
  - `t3code-nvim-follow`: never emits an item twice; never loses a final item when reads repeat or overlap; cursor monotonic except when re-reading open items.
  - `t3code-nvim-snooze`: resolved time > now, and `at` lands on the right weekday across DST (injected tz).
  - `t3code-nvim-board`: the order is stable.
- Insta snapshots for list rendering (transcript items are rendered by the plugin, tested in `tests/nvim/test_render.lua`).
- Fuzz targets (`cargo fuzz`):
  - the proto codec decode, which never panics, honours the max frame size, and round-trips;
  - `image_paths` on arbitrary item JSON;
  - `tail_state` on arbitrary text;
  - the OSC sanitizer, whose output never contains control bytes other than its own;
  - `parse_span`;
  - the follower fed arbitrary read sequences, checked against the invariants above.

**`t3code-nvim-core` (sans-IO):** scripted scenarios of inputs → expected effects:
- send with files, both local and remote;
- a question flow;
- a jump `Activated` → `focus`;
- a daemon restart against the baseline;
- two clients, with replay.

**IO crates, against fakes:**
- `t3code-nvim-mcp` against an in-process fake MCP HTTP server (canned `tools/call`).
- `t3code-nvim-ops` with a fake `ssh` on PATH.
- `t3code-nvim-transport` socket round-trips.

**Neovim:** `nvim --headless -l tests/*.lua` against a fake daemon (canned JSON lines on a socket): list grouping and keys, chat append and reset, reply attachments.

**Zellij:**
- `tools/zellij-inbox-test` repeats facts 1–7: a throwaway session with a `script` pty client and real `notify-pane`s fed by the fake daemon. It asserts the `list-panes -j` attention fields, the jump, the bounce and the remaining entries, then deletes the session and checks for orphaned processes.
- `tools/zellij-term-session-test` checks fact 10 with `LocalBackend`.

**Real T3:** read-only smoke runs only (`list.sub`, `thread.open`, `t3rpc_probe observe`). No sends, settles, snoozes or terminal writes in automated tests.

## 9. Decisions (settled 2026-11-29)

1. **Inbox tab flicker:** accepted. A jump briefly shows "T3 inbox" and then bounces back.
2. **Seen:** only a focused chat window counts, and opening a thread clears its entry (`mark-pane-seen`).
3. **Snooze presets:** read the local `~/.t3/userdata/settings.json` `snoozePresets`, falling back to T3's defaults.
4. **Terminal transport:** SSH first, behind `TerminalBackend`.
   - Backends are selected by a `TermRoute` resolved per environment from `t3code-nvim.toml`. Example: `[term] devinator = ["t3rpc", "ssh"]` means try them in order, and the default is `["ssh"]`. Several backends can coexist.
   - The pty bridge, OSC passthrough, resize and cwd tracking live in a backend-agnostic `t3code-nvim-term` core. Adding the T3 RPC backend later, or something else, means only implementing `TermSession`.
   - The `t3rpc` spike stays in stage 5 but no longer blocks it.
5. **Terminals bind to a thread, as T3 does.**
   - `TermTarget { thread: ThreadKey (required), cwd: thread worktreePath, else the project root }`.
   - `:T3Term` and `t` act on the selected or current thread. There is no scratch thread.
   - The SSH backend uses the same target: `cd <worktree>` on that machine.
6. **One Zellij session per thread:** `t3@<machine>-<tag>`, sanitised for Zellij's session-name rules.
   - Its `default_shell` wrapper is `~/.cache/t3code-nvim/shell/<env>-<tag>.sh`, which runs `exec t3code-nvim term --env <id> --thread <tid>`. Every new pane or tab is a fresh terminal for that thread on that machine.
   - What happens to a thread's resources when it changes is a **policy** (§10), not hard-coded. Starting defaults: a settle you make by hand kills the thread's terminal session; an auto-settle on PR merge leaves it running. `t3code-nvim term-session --prune` applies the policy to sessions left over.

## 10. Lifecycle policy (extension point)

Behaviour such as "a settle you made by hand kills the terminal session, an auto-settle on PR merge keeps it" will be tuned through hands-on use. So it lives in one place, behind one seam, and is never scattered through the inbox, terminal and UI code.

- **Facts (pure, `t3code-nvim-lifecycle`).** T3 records only `settled` and `settledAt`, with no reason (checked read-only on 0.1.13). The cause is therefore inferred by `classify(prev, now, ctx) -> LifecycleEvent`:
  - `Settled { cause }`, where `cause` is:
    - `ByUser`: t3code-nvim sent the settle itself, recorded in the core's own action journal;
    - `AutoMerge`: a linked PR was merged within N minutes of `settledAt`, and T3's `sidebarAutoSettleOnMerge` is on;
    - `AutoIdle`: matches `sidebarAutoSettleAfterDays`;
    - `Elsewhere`: settled from another client;
    - `Unknown`.
  - `Unsettled`, `Archived`, `Snoozed{until}`, `Unsnoozed`, `Gone`, `TurnStarted`, `TurnEnded{ok}`, `IdleFor(d)`.
  - Each inference rule is a small pure function with its own tests, so adding or adjusting one is local.
- **Resources.** Anything per-thread registers as a `Resource` kind: `TermSession`, `NotifierPane`, `Follower`, `ReplyDraft`, and future ones. Each kind supports a fixed verb set: `keep`, `close`, `kill`, `detach`, `mark_stale`.
- **Policy.** `trait LifecyclePolicy { fn decide(&self, ev: &LifecycleEvent, thread: &ThreadView, res: &[ResourceRef]) -> Vec<Action> }`. The default `RulePolicy` reads `[[lifecycle.rule]]` tables from `t3code-nvim.toml`. Example:
  ```toml
  [[lifecycle.rule]]
  on = "settled"; cause = "by_user"; resource = "term_session"; do = "kill"
  [[lifecycle.rule]]
  on = "settled"; cause = "auto_merge"; resource = "term_session"; do = "keep"
  [[lifecycle.rule]]
  on = "idle_for"; after = "7d"; resource = "term_session"; do = "kill"
  ```
  - Rules are first-match-wins, with built-in defaults placed after the user's rules.
  - A Rust impl of the trait can replace `RulePolicy` entirely.
  - `t3code-nvim lifecycle explain <thread>` prints the event, its inferred cause, and the rule that matched (dry run).
- **Execution.** The core turns `Action`s into effects, and the resource owners (the inbox, `TermHost`, followers) carry them out. Owners never decide on their own.
- **Test design:** the `classify` rule table, `RulePolicy` matching, and a proptest that every event and resource pair yields a defined decision.

## 11. Remaining risks

1. **Linked-machine terminals over T3 RPC** need a direct route to that machine's server, or T3 exposing `terminal.*` through the link. Without either, SSH remains the only backend for linked machines.
2. **SSH hosts:** the SSH backend needs `hosts.json` or a working SSH alias per machine. Same as attachments today.
3. **Session sprawl:** one Zellij session per thread can mean many sessions; `--prune` and the session list handle this.
8. Drop `t3code-nvim watch` and `rustyline`? Recommended.
9. **Inbox wiring** is only for the `t3` session. Running more than one inbox (Zellij + desktop) is now just configuration.
10. **Polling stays.** `/mcp` has no push; `terminal.observe` and a thread subscription over the WS RPC could later replace polling for local threads.
4. **Settle-cause inference is heuristic.** T3 gives no reason, so `AutoMerge` versus `Elsewhere` can be wrong. The policy is easy to change, and `t3code-nvim lifecycle explain` shows why each decision was made.

---

## Rev 3: review amendments (Fable review, 2026-11-29). These supersede the sections above where they conflict.

### Architecture fixes
- **Daemon lifetime (C1).** In a `t3` session, the inbox home pane `t3code-nvim inbox-pane` is the explicit keep-alive client for the whole session, started by the `t3code-nvim up` layout. The "exit 10 min after the last client" rule applies only when no inbox client is connected.
- **Sans-IO effect flow (C2).**
  - Every input carries `now`, and pure code never calls `Utc::now()`. That covers `needs_tail`, `ago`, list visibility and snooze resolution.
  - Effects:
    - `CallT3{corr, env, tool, args, timeout}`
    - `Send{client, frame}`
    - `InboxSignal{key, Attention}`
    - `Term{…}`
    - `Persist{…}`
    - `ScheduleTick{at}`
  - Inputs:
    - `ClientHello`, `ClientFrame`, `ClientGone`
    - `T3Result{corr, result}`, arriving in any order
    - `InboxEvent`
    - `Tick{now}`
  - The hub tracks in-flight calls. Each follower has at most one outstanding poll, plus a **generation** counter, so a result that arrives after `thread.close` or a reopen is dropped.
  - The daemon runs a **worker pool per environment** (4 `T3` clients each), so a `send` never queues behind a slow relay poll.
- **Protocol (C3).**
  - **Shape:** JSON-RPC 2.0 from day one: `{jsonrpc, id, method, params}`, with events as notifications. One format for nvim and future RPC clients. JSON lines on the Unix socket, max frame 1 MiB.
  - **Sequencing:** every per-key event carries a monotonic `seq`. `thread.open{key, since?}` resumes from `since` or replays everything.
  - **Backpressure:** each client has a bounded outgoing queue. On overflow the client's streams are dropped and it gets `reset`; the hub never blocks.
  - **Error codes:** a closed set: `need_login`, `version`, `bad_request`, `not_found`, `mode_denied`, `transport`, `t3`, carrying `{tool, message}`.
  - **Handshake and compatibility:** `hello` must be the first frame, and anything else first is answered with `bad_request`. Unknown methods get an error reply and the connection stays open.
  - **`ThreadKey`** is `"<env>:<thread>"`, split at the first `:` only, since thread ids contain colons. The parser is fuzzed.
  - **Thread list:** `threads` is sent as `{full: [...]}` once, then `{upsert: [...], remove: [...]}` as rows change.
  - **New commands:**
    - `login`: the daemon runs OAuth and reports the URL via `info`.
    - `thread.more{key, before}`: scroll back past the initial history.
  - **Attachments:** `send` file entries are `{path} | {data_b64, name}`, so future remote clients can send bytes.
- **Zellij addressing (C4).**
  - The daemon scrubs its `ZELLIJ*` environment and passes `--session <name>` explicitly. The name comes from the `main` or `inbox` client's hello.
  - It `setsid`s, closes stdio and ignores SIGHUP.
  - It respawns the `zellij events` watcher with backoff.
  - `t3code-nvim up` checks for Zellij 0.46.1 or newer.
- **Pane identity (C5).** Notifier panes reconnect with `hello{role: pane, key, zellij_pane_id}`, so the daemon knows pane ids without scanning titles. `list-panes` is used only to clean up orphans. Subagent threads are never tracked.
- **One OSC recipient (C6).** In the transitional stage, exactly one client per key receives `osc`: the first `thread.open{osc: true}`, reassigned when it closes.
- **Honest recovery (I1).** Transitions that happen while the daemon is down can produce NeedsYou or Failed after a restart, but never Done, because Done needs that pane's earlier `133;C`.
- **Start-on-demand (I5).**
  - Two clients can race to spawn the daemon. The loser of the lock exits 0 silently, and clients treat ENOENT or ECONNREFUSED as "retry".
  - The winner takes the lock, unlinks a stale socket, then binds.
  - On a version mismatch: `error code=version`, then the client sends `shutdown{graceful}` (in-flight sends drain for up to 5 s), respawns, and gets `reset` plus a replay.

### Terminals (I2)
- `TerminalBackend::open` returns `Exec(Command) | Stream(Box<dyn TermSession>)`. v1 ships only `Exec`:
  - `SshBackend`: `exec ssh -tt host 'cd <q>; exec "$SHELL" -l'`, with `$SHELL` quoted so it expands remotely.
  - `LocalBackend`: the local machine.
  - The pty bridge, 64 KiB chunking and OSC 7 tracking come only with a future `Stream` backend (T3 RPC).
- Remote command attention lands in the per-thread `t3@…` session's own inbox. That is accepted.
- `ZellijSessionHost` regenerates the session config (your config plus `default_shell`) on every call.
- The README documents the way back to the `t3` session.
- Spike results (framing, credentials, reaching linked machines, `T3RpcBackend` design): [`docs/t3rpc-findings.md`](t3rpc-findings.md).

### Lifecycle (I3): keep the seam, shrink v1
- `t3code-nvim-lifecycle` stays its own pure crate, because it is the user-requested extension point:
  - `trait SettleClassifier { fn classify(&self, ev, ctx) -> SettleCause }` and `trait LifecyclePolicy { fn on(&self, ev: &LifecycleEvent, thread: &ThreadView) -> Vec<Action> }`.
  - `SettleCause` is `#[non_exhaustive]`: `ByUs` (from the hub's action journal) | `AutoMerge` | `Other`.
  - The v1 classifier reports `AutoMerge` only when there is local evidence: a merged linked PR within 10 min of `settledAt`. Otherwise it reports `Other`.
  - The v1 `DefaultPolicy`:
    - `ByUs` settle → kill the term session and retire the notifier pane;
    - `AutoMerge` / `Other` → keep the term session and retire the notifier pane;
    - archived or gone → kill both.
  - Changing behaviour means editing `DefaultPolicy`, or swapping the impl.
- Deferred until a second real rule exists: the TOML rule DSL and `lifecycle explain`.

### Crates (I4)
This deliberately keeps one crate per subsystem, as the user asked, but merges the micro-crates.
- **Pure:** `t3code-nvim-model` (state, tails, norm, keys, list visibility/grouping, snooze preset resolution + `parse_span`, timezone injected), `t3code-nvim-render`, `t3code-nvim-follow`, `t3code-nvim-signals`, `t3code-nvim-lifecycle`, `t3code-nvim-proto` (+ schemars), `t3code-nvim-hub` (sans-IO core).
- **IO:** `t3code-nvim-mcp`, `t3code-nvim-ops`, `t3code-nvim-inbox` (trait + `NullInbox`, no IO deps), `t3code-nvim-inbox-zellij` (OSC builders + a pure `core` module + IO), `t3code-nvim-term` (traits + ssh/local/zellij-host), `t3code-nvim-daemon` (runtime, Unix transport, worker pools, process spawning), `t3code-nvim` (bin).
- **Dependency rules:** `hub` depends only on pure crates; it emits `InboxSignal` effects and never sees `trait Inbox`. Only `t3code-nvim-daemon` wires the trait implementations in.

### Testing (I9) and smaller items
- **Primary end-to-end harness:** a fake MCP HTTP server + the real daemon + a scripted socket client.
- **Zellij tests** are opt-in, behind `T3CODE_NVIM_ZELLIJ_TESTS=1`.
- **Fuzzing:** `cargo fuzz` on nightly.
- **Snooze semantics:** check T3's `at today 18:00` once it has passed (skip, or roll to the next day) in the bundle before coding it (N1).
- **Upgrade path (N3):** `t3_thread_wait` long-poll is the cheap upgrade path for running local threads.

### Final chunk list (implementation order)
Each chunk is delivered on a branch `rebuild/NN-…`, reviewed, fixed, merged to `main`, and pushed.

| # | Scope | Acceptance |
|---|---|---|
| 00 | Workspace skeleton; `t3code-nvim-model`, `t3code-nvim-render`; old binary rewired | `cargo test`; proptests (thread_state totality, waiting≠needs_you); insta snapshots of render_md; fuzz targets tail_state, parse_span, render_md, ThreadKey; `t3code-nvim list` unchanged |
| 01 | `t3code-nvim-follow`, `t3code-nvim-signals`, `t3code-nvim-lifecycle`; `watch.rs` rewritten on top of them | follower fuzz invariants; signal table tests; lifecycle tests; bridge behaviour unchanged |
| 02 | `t3code-nvim-proto`, `t3code-nvim-mcp`, `t3code-nvim-ops` | codec fuzz/round-trip; committed JSON Schema; fake-MCP tests (401, version mismatch); fake-ssh tests |
| 03 | `t3code-nvim-hub` (sans-IO) | scripted scenarios incl. stale-result drop, queue overflow → reset, a single osc recipient, restart baseline |
| 04 | `t3code-nvim-daemon` + `t3code-nvim serve` (`NullInbox`) | E2E with fake MCP: two clients, replay, `since`, kill/restart, spawn race |
| 05 | nvim `client.lua`/`proto.lua`/chat/reply on the socket; old layout still works | headless nvim tests against a fake daemon |
| 06 | nvim app: list, layout, new thread, settle, snooze presets, questions, focus, login | headless tests; manual `:T3` |
| 07 | `t3code-nvim-inbox` + `t3code-nvim-inbox-zellij`, notify/inbox panes, new `t3code-nvim up` layout; **delete** legacy | unit tests on core; opt-in zellij test; `t3code-nvim up --fresh` works |
| 08 | `t3code-nvim-term` v1 (Exec: ssh/local), `ZellijSessionHost` per thread, `t3code-nvim term`/`term-session --prune`, `t` / `:T3Term`, lifecycle wiring | opt-in term-session test; manual |
| 09 | (optional) `examples/t3rpc_probe.rs` read-only spike + findings doc | written answers |
