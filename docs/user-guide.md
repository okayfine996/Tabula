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

Use **+** in the tab strip to open a query in the current pane. The split button opens a query on the right. You can also choose **New Query to the Right** or **New Query Below** from **Workspace Layout**. Splitting the welcome page creates two blank editors. When the tabs overflow, use the arrow at the end of the strip to switch documents by name.

A new query shows results after its first run. Collapse the results to make space for SQL. Running again expands them when the pane has enough height. In a narrow pane, open **…** in the results bar to pin results, choose columns or export. When browsing a table, **Export current page** in the column settings menu exports one page. Use **…** above the table to export the entire table or mark a selected row for deletion. Click the page number at the bottom to change the page size.

| Action | macOS | Windows and Linux |
| --- | --- | --- |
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
- **Find and replace SQL.** Select text and press `⌘ F` on macOS or `Ctrl F` on Windows and Linux to search for it. You can also click the magnifying glass and enter a search term. In the search field, press `Enter` for the next match or `Shift Enter` for the previous one. **Whole word** keeps `name` from matching inside `username`. A replacement such as `$1` is literal unless regular expressions are enabled. The search bar stays with its query when you switch panes. Press `Esc` to return to the editor.
- **View results in a short split.** When space is tight, the result strip stays visible below the editor. Click its chevron to expand the results. If the search bar temporarily takes their place, close it to bring them back.
- **Arrange panels.** The left end of the status bar switches between the database tree and query history. The right end toggles the log and inspector. In **Workspace Layout**, **Query Layout** shows the database tree alone, **Data Browser Layout** adds the inspector on the right, and **Query Log Layout** pairs the tree with the log below. Layouts preserve your tabs and splits. Leaving focus mode restores the previous panels.
- **Inspect data.** Search result columns in the inspector, then use the arrow keys and Enter to go to the first value. Choosing a hidden column reveals it first. Use the back arrow to return to the column list. In a structure tab the inspector shows primary keys, indexes and references. Select a column row to see its type, default and references.

### Navigate between SQL and data

With a database connected, hover over a table or column to see its definition. If Tabula can identify its source, use the definition shortcut above to open the structure tab at that field. **Back** restores the selection and scroll position in your SQL. In a simple SELECT statement, you can also jump from a table alias to its declaration.

Open the **SQL outline** and select a statement, CTE, subquery, table or named parameter to highlight it in the editor. When you open the outline by keyboard, use the arrow keys to browse, `Enter` to jump or `Esc` to return without moving the caret. The inspector follows the SQL cursor, result rows, cells and plan nodes. Click a row number to see the record or select a JSON value to expand its tree. Choose **Lock inspector** to compare the current details with another tab. Click the pin again to follow the selection.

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

### Settings

Press `⌘ ,` (`Ctrl ,`) to open Settings. Choose a category on the left and scroll its contents on the right. Use **SQL editor** for fonts, Vim mode and formatting. Use **Data grid** for row height and data type colors. In **Shortcuts**, click **Apply shortcuts** to save your changes.

Press `⌘ F` (`Ctrl F`) and search for a term such as `preview`, `Ollama`, `NCX` or the name of a command. Your form stays open while you type. Select a result with `↑` or `↓` and press `Enter` to open it. For a provider or shortcut, press `Enter` again to configure the provider or record the shortcut. Press `Esc` to clear a search, then press it again to close Settings.

In **AI assistant**, open **LLM providers** or **External agents**. The back arrow takes you up one level. Click **AI assistant** in the header to return directly to the main AI page. Save a new or edited model before leaving its form.

## Tools

Open **Batch jobs**, **Model designer** or **Local dashboards** from the **Tools** menu. You can open local content without connecting. Models and dashboards use the current tab’s connection profile, or the sample store for an unbound tab. Right-click a disconnected profile in the sidebar to open its local tools.

Choose a transfer or structure comparison directly from **Tools**. Select the source first, then set the target in the tool. With no active session, the data dictionary, data generation, database search and server monitor also ask for a connection. Press Esc to cancel. In a disconnected SQL tab, use **SQL refactoring** in the macOS **Query** menu to rename aliases or extract a CTE.


## SQL assistant

Configure a service in **Settings → AI assistant → LLM providers** to use the SQL assistant. Choose Ollama, OpenAI or Anthropic, or add a model with the address of another OpenAI-compatible service. The local Ollama address defaults to `http://localhost:11434/v1`. Choose **Load models** or enter a model name, then save. Tabula stores keys in the system credential store. Remote services require HTTPS.

Use **AI assistant → Agent settings → Default Tabula model** to choose the model for the SQL assistant and new Tabula Agent threads. Click the model beside the assistant input to switch temporarily.

Press `⌘ I` (`Ctrl I`) in the editor, or choose **AI**, and say what you want. Tabula works on the selection, or on the statement at the cursor. The proposal appears as a comparison in the editor. Accept it, discard it or ask for more changes. One undo restores your text.

- **Fix with AI** appears next to an error, and **Optimize with AI** next to an explain plan.
- **Explain statement with AI** is in the menu of the editor.
- In a table, the button beside the filter turns a description into a condition. It is applied when you choose **Filter**.
- The menu of a table writes comments, sample data and suggestions for its structure in a new query.
- **Choose an action** in the AI bar lists actions such as review and format. In **Settings → AI assistant → Assistant actions** you can write your own and pin those that you use most.
- Tabula selects the tables that the SQL and your request name, up to 20. Choose a table to remove it. Content that looks like it holds a key is refused, and Tabula says where it is.

Tabula asks before sending a connection’s schema to a service for the first time. Under **AI assistant → Privacy and permissions**, enable **Preview every request** to review each request or choose **Reset sharing permissions** to ask again on future requests. **Send log** shows what Tabula handed to each service since the app started.

### Check of names

Tabula compares the tables and columns of a proposal in the editor with the connected database:

| Message | Meaning |
| --- | --- |
| All tables and columns were found | The names exist. **The SQL can still be wrong** |
| Names not found | They can be misspelled, or your account may not see them |
| Names not checked | They come from a subquery or another schema, for example, or a transaction is open |

This works with PostgreSQL, MySQL, MariaDB and SQLite. Other databases say that names cannot be checked yet.

### Agent

Click **Agent** on the right of the status bar or press `⌘ ?` (`Ctrl ?`) to return to the most recent thread for this database. Tabula starts one if needed. With no connection open, this opens Agent settings. Press `⌘ ⇧ A` (`Ctrl Shift A`) to start a separate thread.

The agent looks at tables, columns, keys, indexes and query plans by itself, then answers. With the permission **Read-only**, it can also run read-only queries. With **Read & write**, it can also change data and structures, and you confirm each statement. Without that permission, it only gives you the SQL to run yourself.

#### Starting and switching threads

- When there is room, Agent opens to the right of the query. In narrower windows it opens in the query tab bar. Use the expand button in the header to zoom the pane and restore it. To keep new threads in the query tab bar, enable **Always open new threads in the query tab bar** in **AI assistant → Conversations**. Existing threads stay in place.
- In the message editor, `⌘ ?` (`Ctrl ?`) returns to the workspace. Press it again to resume your draft. Use `⌘ N` (`Ctrl N`) to start a new thread with the same agent.
- Select SQL in the query editor and press `⌘ >` (`Ctrl >`) to append a reference to the latest draft for this database. With no selection, Tabula uses the statement at the cursor. You can review the reference before sending. This shortcut never sends a message or runs SQL.
- Use the `+` in the header to start a separate thread with Tabula Agent, Codex or Claude. To set the default for new threads, open **… → Agent settings**. **Automatic** prefers Tabula Agent and uses an enabled external agent if no model is configured.
- Each thread stays with the connection and database where you started it. The lower left of the editor shows the connection, database, environment and any read-only lock. Changing databases in the sidebar leaves that thread’s target in place.
- Click the history icon at the top left or press `Ctrl Tab` in the editor to search open threads, untitled drafts and threads you saved for this database. Replies continue when you switch tabs. Double-click the title to rename a thread. Use **…** to find messages, copy the conversation as Markdown or open settings.
- Click the model at the lower right to search by model, configuration or service address. Starred models appear first. Changing the model here applies to this thread. Tabula asks before sharing its history with a different service, since the history can include previous replies and query results. Start a new thread to send only the new question.

These shortcuts apply inside the Agent panel. On Windows and Linux, use Ctrl for ⌘ and Alt for ⌥.

| Action | macOS |
| --- | --- |
| Choose an agent for a new thread | `⌘ ⌥ ⇧ N` |
| Add context | `Ctrl ;` |
| Choose permissions | `⌘ I` or `⌘ ⌥ A` |
| Choose a model | `⌘ ⌥ /` |
| Cycle through favorite Tabula Agent models (macOS) | `⌥ Tab` |
| Choose reasoning effort for a supported external agent | `⌘ ⌥ '` |
| Cycle through the current model’s available effort levels | `Ctrl '` |
| Find a message | `⌘ F` |
| Next or previous match | `⌘ G` or `⌘ ⇧ G` |
| Edit the first queued message | `⌘ Ctrl E` (`Ctrl Alt E` on Windows and Linux) |
| Expand or collapse the message editor | `⌥ ⇧ Esc` |
| Open more thread actions | `⌘ ⌥ M` |
| Manage agent skills | `⌘ ⌥ L` |
| Open Tools and permissions | `⌘ ⌥ P` |
| Open Agent settings | `⌘ ⌥ C` |

#### Writing and queuing messages

Draft your first message in the full panel. After you send it, the editor moves to the bottom. Use the expand button for more space. By default, `Enter` sends and `Shift Enter` inserts a newline. If you often write multiline SQL, select the option to send with `⌘ Enter` (`Ctrl Enter`) in **AI assistant → Conversations**. Plain `Enter` then inserts a newline.

Type `/` at the start of a line or click the `+` at the lower left. Type `@` to add context directly. Use the arrow keys to navigate suggestions, `Enter` or `Tab` to choose one and `Esc` to dismiss the list. Choosing a command never sends a question or runs SQL.

| Commands | Action |
| --- | --- |
| `/new`, `/history` | Choose an agent for a new thread or switch threads |
| `/model`, `/mode` | Choose a model or database permissions |
| `/sql`, `/file` | Reference SQL from the editor or attach files and images |
| `/skills`, `/settings` | Open skills or Agent settings |
| `/rename`, `/find` | Rename the thread or find a message |

The moving dots below the latest message show that the agent is working. Hover over them to see the current step. An hourglass means the agent needs your decision. Review the request and use the buttons on the card to continue or stop. With reduced motion enabled, the current step appears as text.

While a reply is streaming, send another message to queue it. The queue holds up to eight messages with their own attachments and processes them in order. Stopping, a failure or a change to the recipient or permissions pauses the queue. Remove a message or clear the editor and move a queued message back into it. If the model or permissions changed, review the message before sending it again.

Once a reply finishes, click an earlier question or its pencil icon to edit it in an empty composer. Send it as a follow-up when ready. The original messages and database actions stay in the thread. In an open thread, the question keeps its `@` references. Reattach any files that you need. A restored question contains only its displayed text, so add references and files again.

Right-click a question or reply to copy that message, copy the thread as Markdown, or jump to the top, the most recent question or the latest content. The Markdown includes visible messages and tool titles. It omits result rows from tool details and the contents of attachments.

#### Permissions and context

- Choose **Structure only**, **Read-only** or **Read & write** below the input. Only you can raise it. A new conversation starts with **Read-only** in a development database, and with **Structure only** in production, in an unknown environment and on a read-only connection. **Read & write** is never the default and only holds for the current conversation. Lowering it takes effect immediately. You can also choose to start every new thread with structure access only under **AI assistant → Privacy and permissions**.
- Queries run in a read-only session, in which the database refuses writes. This works with PostgreSQL, MySQL, MariaDB, ClickHouse and SQLite. With Oracle, SQL Server, Snowflake and ODBC, the agent can only look at the structure.
- **Redis and MongoDB**: the agent can look at keys or collections, and with **Read-only** it can also read their content. It cannot write. These databases have no read-only session, so Tabula only runs reading commands from a list and limits how much each one reads. A read-only account makes this safer. The name of a key can hold personal data itself, such as an email address, and is also sent with **Structure only**. To find the fields of a MongoDB collection, Tabula reads 100 documents on this computer and sends only the names and types of the fields. Commands of modules such as RedisJSON are not supported.
- Up to 50 rows of each query go to the AI service, with up to 200 characters for each value (2,000 for Redis and MongoDB). The queries are also in the query history, marked “Agent”.
- **Point at things**: type `@` to choose a table, a view, a SQL snippet or the SQL in the editor. The structure of the table and the chosen SQL go with the question, and you see them above the input before you send it. Choose a schema to see its tables. A question can point at up to 20 tables.
- **Charts**: if a chart suits a result, the agent draws it in the conversation. The numbers come straight from the result. **Show data** lets you check them, and **Open in the chart tool** lets you change the chart or add it to a dashboard. A chart uses up to 1,000 rows and does not go to the AI service.
- Choose **+ → Attach files or images…**, or drop or paste files to add text, CSV, JSON and SQL files and pictures. You see the name, the size and what will be sent before you send it. Only the start of a long file is sent, with a note of how many lines. A file that may contain a credential is not added, but only common forms are found, so check the files yourself. A saved conversation keeps only the names.
- **Pictures**: first turn on **This model can see pictures** in the model configuration. The location and other hidden data are removed, but Tabula cannot check pictures for passwords, keys or personal data, so check them yourself.
- Put a `SKILL.md` with the rules of your team in `~/.agents/skills/<name>/`, then read it and turn it on under **Settings → AI assistant → Agent skills**. Its description goes with the requests, and its full text goes when the agent needs it. Tabula runs no scripts from it, and a skill cannot change permissions. If the file changes, you have to turn it on again.
- **Plugin tools**: a plugin can offer tools to the agent. Load it under **Settings → Plugins**, then turn its tools on under **AI assistant → Tools and permissions**. Before each use, you see the plugin, the tool and all arguments, and decide. After a yes, the plugin may send the arguments elsewhere, and what it returns goes to the AI service. If its name, its tools or its access change, you have to turn it on again. This applies to new conversations. While the agent waits for your decision, plugins are hidden. To answer with the keyboard then, go from the text field to the button with Shift-Tab. If a plugin does not respond, load it again under **Plugins**.
- Each step is one row. Open it to see the SQL, and what was returned and sent to the AI service.
- If the environment of the connection is production, not set or not known, the agent asks once in a conversation before it reads structures, and each time before it reads a plan or queries data. In other environments it asks before the first query, and you can allow the rest of the conversation. For a saved SQL connection, open the permission menu below your draft, choose **Tools and permissions…** and click the link naming the connection. It opens **Agent access** for this thread’s connection, even when the sidebar shows another one.
- A question can use up to 20 requests, and a step in the database up to 30 seconds. At a limit, the agent sums up what it has found.
- Choose **Stop** to stop the current turn. Escape first dismisses an open menu or search bar or collapses an expanded editor. Press it again to stop.
- Tabula saves a local copy only when you choose **Save conversation**. The copy is unencrypted and may contain database values. You can delete it at any time. Reopening a thread restores its original model configuration or agent when available. Previous tool approvals expire.
- When a conversation gets long, Tabula shortens its older part and tells you. Your questions are kept in full.

#### Configuring external agents

1. Click the `+` in the header and choose **Add Codex…** or **Add Claude…**. You can also use **Settings → AI assistant → External agents**. **Install** downloads a tested version from nodejs.org and npm into Tabula’s directory, about 200 MB. You do not need Node.js installed. You can also select your own adapter with **Choose program…**, disable an agent or uninstall it here.
2. Sign in to Codex on that page or set `OPENAI_API_KEY`. Codex uses the model and service from its settings. On Windows, using an existing Codex login requires Developer Mode. Claude uses your Claude Code login or `ANTHROPIC_API_KEY`. If needed, run the sign-in command shown in settings in a terminal. Subscription sign-in uses your subscription quota and is subject to Anthropic’s terms.
3. In an external thread, click the model at the lower right to load the options offered by the adapter. A reasoning effort selector appears when supported. Changing models reloads the available levels. Choices apply to the open thread and leave the vendor’s global settings unchanged. If the adapter rejects a choice, Tabula stops before sending the question. Refresh the list, choose another model or select **Use agent default**.

External agents make their own requests. Use Tabula Agent when **Preview every request** is on. **Send log** shows only the material Tabula gave to the external program. External agents use the tools Tabula provides, with the same database permissions and confirmations. Tabula accepts only tested adapter versions and refuses to start an adapter when it detects incompatible administrator policies.

#### Letting the agent write

Writes work with PostgreSQL, MySQL, MariaDB and SQLite, and not on read-only connections.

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
