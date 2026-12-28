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

`⌘ K` (`Ctrl K`) opens the command palette, which finds every tool, table and setting.

## SQL assistant

The assistant is off until you add one or more models in **Settings → AI assistant**. It works with Anthropic and with services that follow the OpenAI format, including Ollama on your computer. A new model starts with the address of Ollama (`http://localhost:11434/v1`), and one click changes it to OpenAI or Anthropic. Choose **Load models** to pick a model. Keys are in the credential store of the system. Remote services need HTTPS.

Press `⌘ I` (`Ctrl I`) in the editor, or choose **AI**, and say what you want. Tabula works on the selection, or on the statement at the cursor. The proposal appears as a comparison in the editor. Accept it, discard it or ask for more changes. One undo restores your text.

- **Fix with AI** appears next to an error, and **Optimize with AI** next to an explain plan.
- **Explain statement with AI** is in the menu of the editor.
- In a table, the button beside the filter turns a description into a condition. It is applied when you choose **Filter**.
- The menu of a table writes comments, sample data and suggestions for its structure in a new query.
- **Choose an action** in the AI bar lists actions such as review and format. In **Settings → AI assistant** you can write your own and pin those that you use most.
- Tabula selects the tables that the SQL and your request name, up to 20. Choose a table to remove it. Content that looks like it holds a key is refused, and Tabula says where it is.

The first request for a connection asks whether its structure may be sent to the service. **Settings → AI assistant** has **Preview every request**, and a log of everything that was sent since the app started.

### Check of names

Tabula compares the tables and columns of a proposal in the editor with the connected database:

| Message | Meaning |
| --- | --- |
| All tables and columns were found | The names exist. **The SQL can still be wrong** |
| Names not found | They can be misspelled, or your account may not see them |
| Names not checked | They come from a subquery or another schema, for example, or a transaction is open |

This works with PostgreSQL, MySQL, MariaDB and SQLite. Other databases say that names cannot be checked yet.

### Agent

Press `⌘ ⇧ A` (`Ctrl Shift A`) or choose **Agent** in the toolbar, and ask about the database. The agent looks at tables, columns, keys, indexes and query plans by itself, then answers. With the permission **Read-only**, it can also run read-only queries. With **Read & write**, it can also change data and structures, and you confirm each statement. Without that permission, it only gives you the SQL to run yourself.

- **Permission**: choose **Structure only**, **Read-only** or **Read & write** below the input. Only you can raise it. A new conversation starts with **Read-only** in a development database, and with **Structure only** in production, in an unknown environment and on a read-only connection. **Read & write** is never the default and only holds for the current conversation. Lowering it counts at once.
- Queries run in a read-only session, in which the database refuses writes. This works with PostgreSQL, MySQL, MariaDB, ClickHouse and SQLite. With Oracle, SQL Server, Snowflake and ODBC, the agent can only look at the structure.
- **Redis and MongoDB**: the agent can look at keys or collections, and with **Read-only** it can also read their content. It cannot write. These databases have no read-only session, so Tabula only runs reading commands from a list and limits how much each one reads. A read-only account makes this safer. The name of a key can hold personal data itself, such as an email address, and is also sent with **Structure only**. To find the fields of a MongoDB collection, Tabula reads 100 documents on this computer and sends only the names and types of the fields. Commands of modules such as RedisJSON are not supported.
- Up to 50 rows of each query go to the AI service, with up to 200 characters for each value (2,000 for Redis and MongoDB). The queries are also in the query history, marked “Agent”.
- **Point at things**: type `@` to choose a table, a view, a SQL snippet or the SQL in the editor. The structure of the table and the chosen SQL go with the question, and you see them above the input before you send it. Choose a schema to see its tables. A question can point at up to 20 tables.
- **Charts**: if a chart suits a result, the agent draws it in the conversation. The numbers come straight from the result. **Show data** lets you check them, and **Open in the chart tool** lets you change the chart or add it to a dashboard. A chart uses up to 1,000 rows and does not go to the AI service.
- **Attachments**: choose **Attach**, or drop or paste files, to add text, CSV, JSON and SQL files and pictures. You see the name, the size and what will be sent before you send it. Only the start of a long file is sent, with a note of how many lines. A file that may contain a credential is not added, but only common forms are found, so check the files yourself. A saved conversation keeps only the names.
- **Pictures**: first turn on **This model can see pictures** in the model configuration. The location and other hidden data are removed, but Tabula cannot check pictures for passwords, keys or personal data, so check them yourself.
- **Skills**: put a `SKILL.md` with the rules of your team in `~/.agents/skills/<name>/`, then read it and turn it on under **Settings → AI assistant**. Its description goes with the requests, and its full text goes when the agent needs it. Tabula runs no scripts from it, and a skill cannot change permissions. If the file changes, you have to turn it on again.
- **External agents**: an agent of Claude or Codex can run the conversation. Choose **Add Codex…** or **Add Claude…** in the model menu beside the input of the agent, then **Install**. Tabula downloads the tested version (about 200 MB) from nodejs.org and npm into its own folder, so you do not need Node.js. You can uninstall it under **Settings → AI assistant → External agents**. Claude uses your login in Claude Code (if there is none, run the command shown in the settings in a terminal), or an `ANTHROPIC_API_KEY`. A subscription pays with its own limits, and the terms of Anthropic decide whether you may use it like this. For Codex, sign in at the same place, or set an `OPENAI_API_KEY`, and only the model and the service are taken over from your Codex settings. On Windows, an existing login of Codex needs the developer mode. With **Choose Program…** you can use an adapter that you have installed yourself. It can only use the database tools of Tabula, with the same permissions and confirmations. Tabula only accepts the version that was tested, and refuses if an administrator has set settings for the agent. The send log only has what Tabula hands to the agent, so it cannot be used while **Preview every request** is on.
- **Plugin tools**: a plugin can offer tools to the agent. Load it under **Settings → Plugins**, then turn its tools on under **AI assistant → Plugin tools**. Before each use, you see the plugin, the tool and all arguments, and decide. After a yes, the plugin may send the arguments elsewhere, and what it returns goes to the AI service. If its name, its tools or its access change, you have to turn it on again. This applies to new conversations. While the agent waits for your decision, plugins are hidden. To answer with the keyboard then, go from the text field to the button with Shift-Tab. If a plugin does not respond, load it again under **Plugins**.
- Each conversation is a tab. It belongs to the connection and the database that were open when you started it. Its header shows the target, the environment and whether the connection is read-only.
- Each step is one row. Open it to see the SQL, and what was returned and sent to the AI service.
- If the environment of the connection is production, not set or not known, the agent asks once in a conversation before it reads structures, and each time before it reads a plan or queries data. In other environments it asks before the first query, and you can allow the rest of the conversation. You can change these rules under **Agent access** when you edit the connection.
- A question can use up to 20 requests, and a step in the database up to 30 seconds. At a limit, the agent sums up what it has found.
- Press Escape or choose **Stop** at any time.
- Conversations are not saved on their own. **Save conversation** in the header keeps a copy on this computer, and an empty conversation offers it again. The copy may hold data from the database and is not encrypted. You can delete it at any time.
- When a conversation gets long, Tabula shortens its older part and tells you. Your questions are kept in full.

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
