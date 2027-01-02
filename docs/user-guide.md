# Tabula User Guide

[简体中文](user-guide.zh-CN.md)

## Install

Download the package for your system from [Releases](https://github.com/okayfine996/Tabula/releases). `SHA256SUMS.txt` lists the checksum of each file.

| System | File | Notes |
| --- | --- | --- |
| macOS, Apple Silicon | `Tabula_*_aarch64.dmg` | macOS 11 or later. Open it and drag Tabula to Applications |
| macOS, Intel | `Tabula_*_x64.dmg` | The same |
| Windows x64 | `*-setup.exe` or `.msi` | |
| Windows ARM64 | `*-setup.exe` | |
| Debian, Ubuntu 22.04 or later | `.deb` | `sudo apt install ./tabula_*.deb` also installs the libraries it needs |
| Other Linux | `.AppImage` | `chmod +x` it, then run it. glibc 2.35 or later, a Vulkan driver and at least one font are required |

**If the system warns about an unknown developer.** Release notes say whether the packages are signed. For one that is not, check its checksum first. On macOS, open Tabula once, then choose *System Settings → Privacy & Security → Open Anyway*. On Windows, choose *More info → Run anyway*.

To update, install the new version over the old one. Connections, drafts and settings are kept.

## First steps

1. The first launch opens a sample store in memory. Nothing in it can break. Its data is in the language of the interface; after you change the sample, open it again to switch its language.
2. Choose **New connection**, or paste a URI such as `postgres://user@host:5432/shop`. **Test connection** reports problems before you save.
3. Set the environment of a production server to `Production`. Tabula then marks its window in red. Turn on read-only mode or safe mode for servers where a mistake is expensive.
4. Open a table from the sidebar, or write SQL in a query tab and press `⌘ Enter` (`Ctrl Enter`).
5. Edits in the grid stay local until you preview the SQL and commit it.

## Workspace

The title bar shows the current connection and database. When working across databases, hover over the database icon next to **Run** to check which connection that query uses. Click the icon to switch connections. The status bar shows the server, environment, safe mode and read-only state. Click a status message to read it in full and choose **Copy details** to copy it.

Use **+** in the tab strip to open a query in the current pane. The split button opens a query on the right. In a narrow pane the button may be hidden. Choose **New Query to the Right** or **New Query Below** from **Workspace Layout** at any width. Splitting the welcome page creates two blank editors. When the tabs overflow, use the arrow at the end of the strip to switch documents by name.

A new query shows results after its first run. Collapse the results to make space for SQL. Running again expands them when the pane has enough height. In a narrow pane, open **…** in the results bar to pin results, choose columns or export. When browsing a table, **Export current page** in the column settings menu exports one page. Use **…** above the table to export the entire table or mark a selected row for deletion. Click the page number at the bottom to change the page size.

| Action | macOS | Windows and Linux |
| --- | --- | --- |
| Open settings | `⌘ ,` | `Ctrl ,` |
| Open the command palette | `⌘ K` or `⌘ ⇧ P` | `Ctrl K` or `Ctrl Shift P` |
| Go back, go forward | `Ctrl -`, `Ctrl Shift -` | `Ctrl Alt ←`, `Ctrl Alt →` |
| Switch recent tabs | `Ctrl Tab`, `Ctrl Shift Tab` | `Ctrl Tab`, `Ctrl Shift Tab` |
| Open a table or column definition | `⌘` + click or `F12` | `Ctrl` + click or `F12` |
| Show the SQL outline | `⌘ ⌥ O` | `Ctrl Alt O` |
| Find in open queries | `⌘ ⌥ F` | `Ctrl Alt F` |
| Show diagnostics | `⌘ ⇧ M` | `Ctrl Shift M` |
| Open a query on the right | `⌘ \` | `Ctrl \` |
| Find and replace in SQL | `⌘ F` or `⌘ ⇧ F` | `Ctrl F` or `Ctrl H` |
| Toggle the database sidebar | `⌘ B` | `Ctrl B` |
| Toggle query history | `⌘ ⇧ Y` | `Ctrl Shift Y` |
| Toggle the inspector | `⌘ ⇧ I` | `Ctrl Shift I` |
| Toggle the query log | `⌘ ⇧ J` | `Ctrl Shift J` |
| Enter or leave focus mode | `⌘ ⇧ 1` | `Ctrl Shift 1` |

- **Preview tables.** Click a table in the database tree to preview it in an italic tab. Clicking another table reuses the preview in that pane. Double-click the tab or start editing data to keep it. Tables with pending edits stay open.
- **Switch recent tabs.** Hold `Ctrl` and press `Tab` to cycle through recent tabs, or `Shift Tab` to go in reverse. Release `Ctrl` to switch or press `Esc` to cancel. In the Agent panel, `Ctrl Tab` still opens thread history.
- **Find a document.** Use the title bar arrows to revisit open queries, tables and structure tabs in the order you visited them. Search the command palette for an open tab, table, tool or setting. In the SQL editor, enter `:12:3` in the palette to jump to line 12, column 3. Clicking the position in the status bar starts the same command.
- **Return to a selection.** Switch back to a tab to see your selection on the same page of the same results. In a table, hold `Shift` and press an arrow key to extend it. Reloading the data or restarting Tabula clears the old grid selection.
- **Find and replace SQL.** Select text and press `⌘ F` on macOS or `Ctrl F` on Windows and Linux to search for it. You can also click the magnifying glass and enter a search term. In the search field, press `Enter` for the next match or `Shift Enter` for the previous one. **Whole word** keeps `name` from matching inside `username`. A replacement such as `$1` is literal unless regular expressions are enabled. The search bar stays with its query when you switch panes. Press `Esc` to return to the editor.
- **View results in a short split.** When space is tight, the result strip stays visible below the editor. Click its chevron to expand the results. If the search bar temporarily takes their place, close it to bring them back.
- **Set row height.** Under **Settings → General → Editor → Grid row height**, choose Compact (28 px), Standard (36 px) or Relaxed (44 px). New profiles start with Compact. Existing profiles keep their saved row height.
- **Arrange panels.** The left end of the status bar switches between the database tree and query history. The right end toggles the log and inspector. In **Workspace Layout**, **Query Layout** shows the database tree alone, **Data Browser Layout** adds the inspector on the right, and **Query Log Layout** pairs the tree with the log below. Layouts preserve your tabs and splits. Leaving focus mode restores the previous panels.
- **Inspect data.** Search result columns in the inspector, then use the arrow keys and Enter to go to the first value. Choosing a hidden column reveals it first. Use the back arrow to return to the column list. In a structure tab the inspector shows primary keys, indexes and references. Select a column row to see its type, default and references.

### Find and change settings

Click **Settings** in the status bar or press `⌘ ,` (`Ctrl ,`) to open the [Settings window](screenshots/settings-light.png). You can keep it next to your workspace. Opening Settings again from the workspace brings the same page back to the front.

- Start typing as soon as Settings opens. Try `row height` or `行高`. Press `⌘ F` (`Ctrl F`) to return to the search box. The sidebar shows matching categories and the right pane shows the matching controls. Clearing the search restores the previous page, including any unfinished model form.
- Press `↓` in the search box to reach the categories. Use `↑` and `↓` to move, `→` to expand a category, `←` to return to the parent or collapse it, and `Enter` to open it. Press `⌘ ⇧ E` (`Ctrl Shift E`) to switch between the sidebar and the content.
- Changes under **General** take effect immediately. Click the reset arrow next to a setting to restore its default. **Edit in settings.toml** opens your configuration file in the system’s default application.
- In **Shortcuts**, select a key combination, press the new keys and choose **Apply shortcuts**. If another command already uses that combination, try another one or press `Esc` to cancel recording.
- Press `Esc` to close Settings. If a menu, shortcut recorder or font name field is active, the first `Esc` dismisses that control.

### Navigate between SQL and data

With a database connected, hover over a table or column to see its definition. If Tabula can identify its source, use the definition shortcut above to open the structure tab at that field. **Back** restores the selection and scroll position in your SQL. In a simple SELECT statement, you can also jump from a table alias to its declaration.

Open the **SQL outline** and select a statement, CTE, subquery, table or named parameter to highlight it in the editor. When you open the outline by keyboard, use the arrow keys to browse, `Enter` to jump or `Esc` to return without moving the caret.

If the draft is linked to a saved SQL connection, you can use the outline, jump to local aliases and check syntax while disconnected. Tabula uses the configured database dialect. Reconnect to look up table and column definitions.

The inspector follows the SQL cursor, result rows, cells and execution plan. Click a row number to see the record or select a JSON value to expand its tree. In an execution plan, the inspector first shows node and scan counts. Select a node in the list or graph to see the metrics the database reported for it. Choose **Lock inspector** to compare the current details with another tab. Click the pin again to follow the selection.

- **Find in open queries** searches open queries and scripts for literal text, ignoring case. Use the arrow keys and `Enter` to open a match. If you see **Partial results**, narrow the search or close unrelated scripts.
- **Diagnostics** lists local syntax issues. Click one to go to its location. If a wrench appears, use it to remove an extra token. You can undo the change. Neither checking nor fixing executes SQL. The outline and local syntax checks support up to 64 KiB per SQL document.

### Compare two query results

1. Click the pin in the results bar. Edit the SQL and run it again in **the same tab**.
2. Open the pin menu and choose **Compare with pinned result 1**. Tabula uses a matching primary key when both results come from the same table on the same connection and include that key. To choose different columns, click the key icon. The combination must be unique within each result and contain no `NULL` values.
3. The list starts with added, deleted and modified rows. Turn off **Changes only** to see every row. Open a row to compare fields side by side and click either value to copy it. Only fetched rows are compared. Filters or page boundaries can make a row appear on just one side.

When editing table data, open the SQL preview and select **Compare values** to check the changes before committing them. Viewing or copying a value leaves the edits pending.

### Save and restore layouts

Choose **Workspace Layout → Save layout…** to name the current arrangement of panes and panels. Select it in the same menu to put open tabs back into their groups. New tabs and current drafts stay open. Use **Delete layout…** to remove a saved arrangement.

After a normal shutdown, Tabula restores splits, panel sizes, the active tab, the SQL selection and scroll position. Tables remember column widths, hidden and frozen columns, sort order, page size and filters. Restoring the workspace does not run your SQL. Reconnect, review the filters and click **Load data** when ready.

## Tools

Open **Batch jobs**, **Model designer** or **Local dashboards** from the **Tools** menu. You can open local content without connecting. Models and dashboards use the current tab’s connection profile, or the sample store for an unbound tab. Right-click a disconnected profile in the sidebar to open its local tools.

Choose a transfer or structure comparison directly from **Tools**. Select the source first, then set the target in the tool. With no active session, the data dictionary, data generation, database search and server monitor also ask for a connection. Press Esc to cancel. In a disconnected SQL tab, use **SQL refactoring** in the macOS **Query** menu to rename aliases or extract a CTE.


## SQL assistant

Configure a service in **Settings → AI assistant → LLM Providers** to use the SQL assistant. Choose Ollama, OpenAI or Anthropic, or add a model with the address of another OpenAI-compatible service. The local Ollama address defaults to `http://localhost:11434/v1`. Choose **Load models** or enter a model name, then save. Tabula stores keys in the system credential store. Remote services require HTTPS.

Choose **Agent Settings → Default Tabula model** for new Tabula Agent threads. Under **Inline Assistant**, select a separate primary model or follow that default. The model picker next to the prompt changes only the current session.

In the SQL editor, press `⌘ I` (`Ctrl I`) or click **AI**. The assistant works on the selected text in up to eight ranges, or on the current statement when there is no selection. To write at the caret, enable insertion under **Inline Assistant**. Explain, fix and optimize still use the relevant statement.

The prompt opens above that SQL. The editor leaves blank lines for it, so it covers no text. It moves with the SQL when you edit above it, and stays at the edge of the editor when you scroll away. During a review, the buttons are above the current change.

- **Fix with AI** appears next to an error, and **Optimize with AI** next to an explain plan.
- **Explain statement with AI** is in the menu of the editor.
- In a table, the button beside the filter turns a description into a condition. It is applied when you choose **Filter**.
- The menu of a table writes comments, sample data and suggestions for its structure in a new query.
- **Choose an action** in the AI bar lists actions such as review and format. In **Settings → AI assistant → Assistant Actions** you can write your own and pin those that you use most.
- Under **Inline Assistant**, choose how to infer schema context. The default uses both the SQL and the prompt. You can use only SQL or switch to manual selection. Explicit references and the table being filtered still count. Click a table to remove it. The limit is 20 tables. Tabula blocks suspected credentials and identifies where it found them.

### Generate and review SQL

- Type `@` or press `Ctrl ;` to add context. Choose tables, snippets, editor SQL, excerpts from threads on the same database or enabled skills. You can also attach files and images. The up and down arrows recall the last 20 prompts for the current query. Disabling prompt history clears it.
- In **Inline Assistant → Compare with**, add up to two other models. Each model receives a separate request for each range, which may increase cost. Check the recipients and material in the preview, then choose **Send** or press `⌘ Enter` (`Ctrl Enter`). Switch candidates with `Ctrl [` and `Ctrl ]` without resending. A failed model leaves the other candidates available.
- In the diff, use `F8` or `Shift F8` to move between changes. Press `⌘ Y` to keep a change or `⌘ ⌥ Z` to skip it. On Windows and Linux, substitute `Ctrl` for `⌘` and `Alt` for `⌥`. Press `Enter` to apply the chosen changes or `Esc` to discard them. Run is disabled during review. One undo restores the previous SQL.
- Choose **Review SQL changes** in an Agent reply or an expanded tool step to compare SQL with your selection or the current statement. Turn on **Agent Panel → Review SQL before replacing** to hide direct insertion. You can still open SQL in a new query. Applying a change never executes it.
- While another candidate is generating, `Esc` stops pending requests and keeps completed candidates. **Discard** restores the original SQL and results pane. After skipping changes, **Copy full suggestion** still copies the original proposal. You can quote the inline reply in a thread.

### AI settings and sharing

Search by setting name in **Settings → AI assistant**. Where available, a reset button restores a single option to its default.

| Page | What you can change |
| --- | --- |
| Agent Settings | Enable AI, choose defaults for new threads, configure the send key and preview requests. Turning AI off stops generation and pauses queues. Drafts, models and sharing grants are kept |
| External Agents | Install and enable external programs, review authentication and available options. Previewing every request pauses external agents |
| LLM Providers | Configure reasoning effort or temperature, output limit and picture support per model. Choose options supported by the service and model. Reset the parameters if the service rejects them |
| Agent Panel | Status bar button, new pane width or height, thread list, content width, composer height, turn statistics, tool results, notifications and alert sound. Sleep prevention pauses during approval requests |
| Inline Assistant and Assistant Actions | Editor button, primary and comparison models, context, prompt history, actions and shortcuts |
| Context and Usage | Automatic compression and its threshold, title model, optional titles, requests per turn, query timeout and rows shared per result |
| Agent Profiles | Choose an initial model and tools for each task, and a default profile for new threads |
| Tools and Permissions | Default tool policy, overrides, current connection rules and plugins |
| Data Sharing | Preview every request, filter grants by database, service or feature, and revoke individual grants or all grants |
| Instructions | Personal and database instructions for Tabula Agent, the Inline Assistant or both |
| Agent Skills | Review local skills and choose which the Agent can read |
| Send Log | Recipients, request contents and outcomes during this session |

Check the connection, database, service and feature before the first request. The inline assistant, Minimal mode and the database Agent have separate grants. Changes to the target, account or environment may require consent again. Older grants without a target also need confirmation. Enable **Preview every request** in **Data Sharing**. Filter grants by database, service or feature to revoke them individually. **Revoke all permissions** also affects grants hidden by the filter. Revoking a grant prompts again on the next send. Data already sent cannot be recalled. **Send Log** shows material handed to services during this run.

### Reference workspace content

Type `@` in the Agent or inline assistant. Choose an available category with the arrow keys, press `Tab`, then type part of a name. You can also type a table name or a prefix directly. Press `Tab` to attach the selection. Click a reference or its preview button to inspect it. Scroll through long lists of references and files. Use the arrow buttons in the preview to move between items. Press `Esc` to return to the draft. Removing a reference also removes its marks from the draft. Undo restores them. A reference keeps the version you selected. Add it again to include later edits.

| Type | What you can attach |
| --- | --- |
| `@object:` | Find tables, views and other database objects when structure access is available. Select a schema to browse its tables |
| `@editor` | In the Agent, quote the current selections or, with no selection, the statement at the cursor |
| `@query:` | Find open queries on this connection by tab title, including saved query names and script filenames. Up to eight nonempty selections are included in document order. With no selection, the full query is included. The limit is 16,000 characters. The inline assistant excludes its own editor |
| `@thread:` | Search open and saved thread titles on this database, including older history. Excerpts contain recent messages and omit drafts, tool details and attachments. You can still open older records without a known target in history |
| `@snippet:` | Find a local SQL snippet by name. Tabula reads the SQL when you select the snippet |
| `@skill:` | Attach an enabled skill. Tabula checks its version again before sending |
| `@file` | Choose a local file or image |
| `@diagnostics` | Current local SQL diagnostics with line and column numbers |
| `@error` | The error returned by the last run of the current query |
| `@plan` | The existing execution plan for the current query |

The last three appear in Tabula Agent and the SQL inline assistant when available. Attaching them does not execute SQL or add result rows. Errors and plans can contain data values. Review the full request before sending. After editing the SQL, check that the output still applies before quoting it.

### Instructions

In **Instructions**, add personal preferences such as “Capitalize SQL keywords and explain queries in English.” When connected, add business conventions for the current database. Database instructions take precedence and are tied to the connection, server, account, database, namespace and environment. Minimal mode uses only personal instructions. External agents and automatic title requests omit both.

Each entry is limited to 4,096 bytes and stored in the local settings file. Keep credentials and sensitive data out. Choose where to apply each entry before saving. The composer shows the active instruction categories, and request previews include the full text. Changing instructions invalidates affected previews and stops related generation. Removing an entry stops automatic inclusion in new requests. Existing replies may still quote it.

### Check of names

Tabula compares the tables and columns of a proposal in the editor with the connected database:

| Message | Meaning |
| --- | --- |
| All tables and columns were found | The names exist. **The SQL can still be wrong** |
| Names not found | They can be misspelled, or your account may not see them |
| Names not checked | They come from a subquery or another schema, for example, or a transaction is open |

This works with PostgreSQL, MySQL, MariaDB and SQLite. Other databases say that names cannot be checked yet.

### Agent

Click **Agent** on the right of the status bar or press `⌘ ?` (`Ctrl ?`) to return to the most recent thread for this database. Tabula starts one if needed. With no connection open, this opens Agent Settings. Press `⌘ ⇧ A` (`Ctrl Shift A`) to start a separate thread.

Available tools depend on the engine, connection safeguards, thread permissions and **Tools and Permissions**. Use **Minimal** to discuss SQL and attachments, **Structure only** to inspect schema and supported plans, or **Read-only** to run queries. **Read & write** lets you review each write. Keep a lower permission when you only want a draft.

#### Agent profiles

Create or duplicate up to 16 profiles in **Settings → AI assistant → Agent Profiles**. For example, enable only structure and plan tools for schema exploration. Choose an initial model or keep the current model. The default profile applies to new Tabula Agent threads. Change the active thread’s profile beside the composer or with `/profile`.

Connection safeguards, thread permissions and global tool rules still apply. Returning to the standard profile keeps the current model. Switching profiles pauses the queue. Saved threads and forks retain their profile. If that profile changes or is deleted, select a profile again before sending.

#### Starting and switching threads

- In **Agent Settings → New thread location**, choose right, left, bottom or the query tab bar. Tabula reuses existing panes and falls back to a tab when space is limited. Set the initial width or height under **Agent Panel**. Existing panes stay in place. Use the expand button in the header to zoom in or restore the layout.
- In the message editor, `⌘ ?` (`Ctrl ?`) returns to the workspace. Press it again to resume your draft. Use `⌘ N` (`Ctrl N`) to start a new thread with the same agent.
- Select SQL in the query editor and press `⌘ >` (`Ctrl >`) to append a reference to the latest draft for this database. With no selection, Tabula uses the statement at the cursor. You can review the reference before sending. This shortcut never sends a message or runs SQL. You can also copy several selected lines and paste them into the input, where they become a reference. Press `⌘ ⇧ V` (`Ctrl Shift V`) to paste plain text.
- Use the `+` in the header to start a separate thread with Tabula Agent, Codex or Claude. To set the default for new threads, open **… → Agent Settings**. **Automatic** prefers Tabula Agent and uses an enabled external agent if no model is configured.
- Each thread stays with the connection and database where you started it. The lower left of the editor shows the connection, database, environment and any read-only lock. Changing databases in the sidebar leaves that thread’s target in place.
- Click the history icon to search open threads, drafts and all saved threads for this database. Titles support fuzzy matching. Use `Page Up` and `Page Down` to browse up to 50 saved threads per page. Hold `Ctrl` and use `Tab` or `Shift Tab` to cycle through open threads. Release `Ctrl` to choose.
- Press `⌘ ⌥ ;` in a query or an Agent thread to focus the thread list. Use `⌘ F` to edit the filter, `⌘ G` to include or hide saved threads, the arrow keys to select a thread and `Enter` to open it. Use `Shift Backspace` to archive a completed thread. Resolve drafts, queued messages and running tasks first.
- Press `⌘ ⌥ J` in the Agent to show or hide the list. It marks unread replies and pending approvals. Double-click a title to rename the thread. When the list sits beside the thread, drag the divider to change the width for this workspace session. Double-click it to restore the width in **Agent Panel**.
- Click the model at the lower right to search by model, configuration or service address. Starred models appear first. Changing the model here applies to this thread. Tabula asks before sharing its history with a different service, since the history can include previous replies and query results. Start a new thread to send only the new question.
- Select a thread title model under **Context and Usage**. Tabula uses the thread model unless you choose another model with the same service URL and credential setting. Manual generation previews the excerpt and recipient. Automatic titles send one extra request after the first reply. This is off by default and pauses when you preview every request.

These shortcuts apply inside the Agent panel. On Windows and Linux, use Ctrl for ⌘ and Alt for ⌥.

| Action | macOS |
| --- | --- |
| Choose an agent for a new thread | `⌘ ⌥ ⇧ N` |
| Add context | `Ctrl ;` |
| Choose permissions | `⌘ I` or `⌘ ⌥ A` |
| Choose a model | `⌘ ⌥ /` |
| Cycle through favorite Tabula Agent models (macOS) | `⌥ Tab` |
| Choose reasoning effort when configured and supported | `⌘ ⌥ '` |
| Cycle through the current model’s available effort levels | `Ctrl '` |
| Find a message | `⌘ F` |
| Next or previous match | `⌘ G` or `⌘ ⇧ G` |
| Edit the first queued message | `⌘ Ctrl E` (`Ctrl Alt E` on Windows and Linux) |
| Send the draft or the first queued message immediately | `⌘ ⇧ Enter` or `⌘ ⇧ ⌥ Enter` |
| Toggle steering for the first queued message | `⌘ Ctrl S` (`Ctrl Alt S` on Windows and Linux) |
| Remove the first queued message or clear the queue | `⌘ ⇧ Backspace` or `⌘ ⌥ Backspace` |
| Expand or collapse the message editor | `⌥ ⇧ Esc` |
| Open more thread actions | `⌘ ⌥ M` |
| Manage agent skills | `⌘ ⌥ L` |
| Open Tools and Permissions | `⌘ ⌥ P` |
| Open Agent Settings | `⌘ ⌥ C` |

#### Writing and queuing messages

Draft a question in the composer. Click its expand button for more space. By default, `Enter` sends and `Shift Enter` inserts a new line. If you often paste or type multi-line SQL, switch to `⌘ Enter` (`Ctrl Enter`) in **Agent Settings**. Then `Enter` inserts a new line.

Type `/` at the start of a line or click the `+` at the lower left. Type `@` to add context directly. Use the arrow keys to navigate suggestions, `Enter` or `Tab` to choose one and `Esc` to dismiss the list. Choosing a command never sends a question or runs SQL.

| Commands | Action |
| --- | --- |
| `/new`, `/history` | Choose an agent for a new thread or switch threads |
| `/model`, `/mode`, `/profile` | Choose a model, database permissions or an Agent profile |
| `/thread` | Quote an excerpt from an open or saved thread on the current database |
| `/sql`, `/file` | Reference SQL from the editor or attach files and images |
| `/skills`, `/instructions`, `/settings` | Open skills, instructions or Agent Settings |
| `/rename`, `/find` | Rename the thread or find a message |
| `/explain`, `/optimize` | Draft a request to explain or optimize SQL from the editor |
| `/schema`, `/table` | Explore relationships or choose an object to reference |
| `/compact`, `/fork` | Compact an existing thread or branch from its history |
| `/markdown` | Open the thread as a read-only Markdown tab |

The moving dots below the latest message show that the agent is working. Hover over them to see the current step. An hourglass means the agent needs your decision. Review the request and use the buttons on the card to continue or stop. With reduced motion enabled, the current step appears as text.

#### Review drafts and answer questions

- **SQL drafts**: when you ask for SQL to be written or changed, the agent puts the whole statement in the thread as a draft. It does not run, and the editor does not change. Choose **Review SQL changes** to compare it with the current statement, or **Open in query**.
- **Open items**: the line above the input counts the drafts to review and the writes of this thread, with the rows they changed. Open it to jump to a step, remove a draft or open a check query. A draft leaves the list when its review opens or when it goes into an editor. In a saved thread that you open again, old drafts stay in the thread but are not listed.
- **Questions**: when something important is missing, the agent asks and waits. Pick an option, type an answer or choose **Skip**. Your answer goes to the AI service. It never allows a database operation.
- **Thoughts**: if the model sends its reasoning, the thread shows it in a closed row. It stays in this window and is not saved, copied or searched.
- **Busy services and cut replies**: when a service is busy or limits requests, Tabula tries again up to twice and shows the wait. It does not do so while you preview each request. After a reply was cut short, choose **Continue** next to the notice. The draft in the input stays as it is.

Click the crosshair at the bottom left of the input to follow the tool steps. The latest step stays at the top of the thread with its status and read-only SQL. Click the arrow to jump to the full step. Following never changes the query editor, expands result rows or confirms a request for you. Each thread has its own switch. It is unavailable in **Minimal**. With the default send keys, press `⌘ Enter` (`Ctrl Enter`) to send a message and start following. If you chose that combination for sending, it only sends.

While a reply is streaming, send another message to queue it. The queue holds up to eight messages with their own attachments and processes them in order. Stopping, a failure or a change to the recipient or permissions pauses the queue. Remove a message or clear the editor and move a queued message back into it. If the model or permissions changed, review the message before sending it again.

Sending immediately interrupts the current model reply. Tabula Agent can also use the first queued message to steer its next model call. Running database operations have a separate stop path.

Once a reply finishes, click an earlier question or its pencil icon to edit it in an empty composer. Send it as a follow-up when ready. The original messages and database actions stay in the thread. In an open thread, the question keeps its `@` references. Reattach any files that you need. A restored question contains only its displayed text, so add references and files again.

Right-click a question or reply to copy that message, copy the thread as Markdown, or jump to the top, the most recent question or the latest content. The Markdown includes visible messages and tool titles. It omits result rows from tool details and the contents of attachments.

Use `/fork` or branch from an individual message to try another approach. A branch never replays SQL or inherits tool approvals. `/compact` extracts a local recap for subsequent requests. Earlier messages remain visible. Branching and compacting leave completed database operations in place.

#### Permissions and context

- **Default thread permissions** offers **Connection default**, **Structure only** and **Minimal**. Connection defaults start supported development databases in **Read-only**. Production, unknown environments and read-only connections start in **Structure only**. Select **Read & write** or **Bypass** explicitly inside a thread. Switching to **Minimal** stops generation. Existing history can still include earlier results. Start a new thread to isolate them.
- Queries run in a read-only session, in which the database refuses writes. This works with PostgreSQL, MySQL, MariaDB, ClickHouse and SQLite. With Oracle, SQL Server, Snowflake and ODBC, the agent can only look at the structure.
- **Redis and MongoDB**: the agent can look at keys or collections, and with **Read-only** it can also read their content. It cannot write. These databases have no read-only session, so Tabula only runs reading commands from a list and limits how much each one reads. A read-only account makes this safer. The name of a key can hold personal data itself, such as an email address, and is also sent with **Structure only**. To find the fields of a MongoDB collection, Tabula reads 100 documents on this computer and sends only the names and types of the fields. Commands of modules such as RedisJSON are not supported.
- By default, each query sends up to 50 rows. Lower the limit to as few as one in **Context and Usage**. Values are limited to 200 characters each, or 2,000 for Redis and MongoDB. Truncated results are marked as incomplete. These queries are labeled **Agent** in query history.
- Type `@` to choose a table, view, SQL snippet, editor SQL, enabled skill or excerpt from a thread on this database. Excerpts include recent messages and omit drafts, tool details and attachments. Choose a schema to browse its tables. A question can reference up to 20 tables.
- **Charts**: if a chart suits a result, the agent draws it in the conversation. The numbers come straight from the result. **Show data** lets you check them, and **Open in the chart tool** lets you change the chart or add it to a dashboard. A chart uses up to 1,000 rows and does not go to the AI service.
- Choose **+ → Attach files or images…**, or drop or paste files to add text, CSV, JSON and SQL files and pictures. You see the name, the size and what will be sent before you send it. Only the start of a long file is sent, with a note of how many lines. A file that may contain a credential is not added, but only common forms are found, so check the files yourself. A saved conversation keeps only the names.
- **Pictures**: first turn on **This model can see pictures** in the model configuration. The location and other hidden data are removed, but Tabula cannot check pictures for passwords, keys or personal data, so check them yourself.
- Put a `SKILL.md` with the rules of your team in `~/.agents/skills/<name>/`, then read it and turn it on under **Settings → AI assistant → Agent Skills**. When automatic skill access is allowed, the Agent gets descriptions and can request the full text. Attaching a skill with `@` includes its full text directly. Tabula runs no scripts from it, and a skill cannot change permissions. If the file changes, you have to turn it on again.
- Load a plugin under **Settings → Plugins**, then enable its tools in **AI assistant → Tools and Permissions**. By default, review the tool and all arguments before each use. Plugins may forward arguments elsewhere, and the result goes to the AI service. Re-enable a plugin after its name, tools or permissions change. Plugins are hidden during confirmation. Press `Shift Tab` from the input to reach the buttons.
- Each step is one row. Open it to see the SQL, and what was returned and sent to the AI service.
- By default, production and unknown environments ask once per thread for schema and every time for plans and queries. Other environments ask before the first query and let you grant permission for the thread. Edit the connection rules in **Tools and Permissions**.
- **Default tool policy** applies to tools without an override. Choose **Ask every time** or **Deny** for schema, plans, queries, writes, skill retrieval and plugins individually. For example, set the default to **Deny** and schema access to **Ask every time** to allow only approved schema reads. Overrides cannot raise thread or connection permissions. Restrictions still apply in **Bypass** mode. Changing them or the row limit stops generation and pauses queues.
- The default limits are 20 model calls per turn and a 30-second wait per database step. Reduce either in **Context and Usage**. Tabula Agent reserves the last call for a summary. External agents manage their own model calls.
- Choose **Stop** to stop the current turn. Escape first dismisses an open menu or search bar or collapses an expanded editor. Press it again to stop.
- Saving or archiving writes an unencrypted local copy that can include database values. Archiving closes a thread after saving it. Resolve drafts, queued messages and active work first. Restoring tries to select the previous model or external agent and leaves tool approvals behind.
- Click the usage indicator to see how much of the request budget the last request used and the token counts reported by the service. Automatic compression starts at 90% of Tabula’s 64,000-character request budget by default. The hard limit remains when automatic compression is off. Use `/compact` to shorten a thread locally.

#### Configuring external agents

1. Click the `+` in the header and choose **Add Codex…** or **Add Claude…**. You can also use **Settings → AI assistant → External Agents**. **Install** downloads a tested version from nodejs.org and npm into Tabula’s directory, about 200 MB. You do not need Node.js installed. You can also select your own adapter with **Choose Program…**, disable an agent or uninstall it here.
2. Sign in to Codex on that page or set `OPENAI_API_KEY`. Codex uses the model and service from its settings. On Windows, using an existing Codex login requires Developer Mode. Claude uses your Claude Code login or `ANTHROPIC_API_KEY`. If needed, run the sign-in command shown in settings in a terminal. Subscription sign-in uses your subscription quota and is subject to Anthropic’s terms.
3. In an external thread, click the model at the lower right to load the options offered by the adapter. A reasoning effort selector appears when supported. Changing models reloads the available levels. Choices apply to the open thread and leave the vendor’s global settings unchanged. If the adapter rejects a choice, Tabula stops before sending the question. Refresh the list, choose another model or select **Use agent default**.

External agents make their own requests. Use Tabula Agent when **Preview every request** is on. **Send Log** shows only the material Tabula gave to the external program. External agents use the tools Tabula provides, with the same database permissions and confirmations. Tabula accepts only tested adapter versions and refuses to start an adapter when it detects incompatible administrator policies.

#### Letting the agent write

Writes are supported on PostgreSQL, MySQL, MariaDB and SQLite. Read-only connections block writes. The confirmation steps below describe **Read & write**. **Bypass can run and commit writes directly, including high-risk statements and changes with unexpected row counts. It can also run plugin tools without prompting.** Use it only in trusted environments. Set individual tools to **Ask every time** or **Deny** as needed.

- **You confirm each statement**: before it runs, you see the whole statement, the target, how many rows it should change and whether it can be rolled back. The line “The agent says” comes from the model, so trust the statement and not the line. A confirmation holds for this one statement.
- **Unexpected rows**: if data changes in a transaction and the number of rows is not the expected one, or could not be known before, nothing is committed yet. You decide whether to commit or roll back. Without a decision, it is rolled back after 2 minutes. A statement that cannot be rolled back takes effect at once.
- **Large damage**: to drop an object, empty a table or change rows without a condition, you have to type the name of the object.
- **No second try**: if a write does not go through, the ones after it do not run. If the connection is lost, the step shows **Result unknown**. Open it to find a query with which you can check.
- **Production**: writes are off. To allow them, edit the connection and choose **Allow writes to this production connection** under **Agent access**. After a change of the server address or the user, you have to do this again.
- The agent cannot change accounts, permissions or settings of the server.

The expected number does not include rows that triggers or cascading foreign keys change.

A read-only session cannot prevent every side effect, such as a function that calls another service. For important databases, use an account that can only read.

## Run jobs without a window

```sh
tabula list-jobs
tabula run-job "Nightly copy" --allow-write
```

The exit code is not zero when a step fails. On macOS the program is `/Applications/Tabula.app/Contents/MacOS/tabula`. On Windows, pipe the output to see it in a console: `tabula list-jobs | more`.

## Limits

- A query result holds up to 250,000 rows or 8 million values. For more, export the table, which streams to the file, or add a `LIMIT`.
- Oracle, SQL Server, Snowflake and ODBC connections work, but new features go to the open-source databases first. Snowflake has been tested only against a mock server.
- ODBC grids are read-only.
- A plugin panel stays open until you restart Tabula.

## Where your data is

| | Settings and connections | Drafts, history and logs |
| --- | --- | --- |
| macOS | `~/Library/Application Support/dev.Tabula.Tabula` | The same folder |
| Linux | `~/.config/tabula` | `~/.local/share/tabula` |
| Windows | `%APPDATA%\Tabula\Tabula\config` | `%APPDATA%\Tabula\Tabula\data`; logs in `%LOCALAPPDATA%\Tabula\Tabula\data` |

The settings folder contains `dock-layout.json`. It stores layouts and view settings, including filters that may contain sensitive data. Review the file before sharing it. Query drafts are stored separately. Results, pins, pending grid edits and locked inspector contents stay out of the layout file.

Passwords are in the credential store of the system: Keychain, Credential Manager or Secret Service. They are never in these folders. To move to another computer, use **Settings → Connections → Export encrypted package**.

To remove everything, uninstall the program, delete these folders, and delete the entries of Tabula in the credential store.

## Privacy

Tabula has no account, no telemetry and no server of its own. It connects only to:

- the databases, proxies and tunnels that you set up;
- the AI service that you set up, when you send a request, ask for suggested comments or load its list of models. A request holds your words, the SQL that you work on, and the names, types and keys of related tables. Fixing and optimizing also send the error message or the explain plan, which can contain values from your data. The assistant never sends query results. The agent also sends the names and comments of the databases, tables, columns and indexes that it reads, and query plans. With the permission **Read-only** or **Read & write**, it also sends query results, up to 50 rows for each query, and the number of rows that a write changed or its error message. The send log in the settings shows the full text of each request, and is kept in memory only. Loading the list sends only the key;
- the mail server and web addresses that you put into a job;
- `api.github.com`, when you check for updates. The automatic check is off until you turn it on. The request holds the name `Tabula` and nothing else about you. GitHub sees your IP address, as with any request.

Query history and drafts are stored on your computer and contain the SQL that you wrote. Logs and crash reports contain no SQL, data, host names or passwords.

## Troubleshooting

**Tabula quit unexpectedly.** Your drafts are saved while you type and come back at the next launch. *Settings → About* names the crash report. Read it, then attach it to an issue.

**The saved connections cannot be read.** The file is damaged, or a newer version of Tabula wrote it. Install the newer version again to get them back. If you save a connection first, Tabula keeps the old file next to the new one as `connections.unreadable-<time>.toml`.

**The window does not open on Linux.** Install a Vulkan driver, for example `mesa-vulkan-drivers`, and a font, for example `fonts-dejavu-core`. Start Tabula from a terminal to see the error.

**The password is not saved, or the credential store cannot be read.** On Linux, a Secret Service such as GNOME Keyring or KWallet has to be running and unlocked. On macOS, unlock the login keychain. You can also set the connection to ask for the password each time.

**A connection fails.** *Test connection* names the reason. Check the port, whether the server requires TLS, and whether the host is reachable only through an SSH tunnel.

**ODBC shows no data sources.** See the [ODBC guide](odbc.md).

## Get help

Choose **Help → Report an Issue**, or open [the issue form](https://github.com/okayfine996/Tabula/issues/new/choose). *Settings → About → Copy version details* gives the version and system. Leave out real credentials and data. Report security problems as described in [`SECURITY.md`](../SECURITY.md).
