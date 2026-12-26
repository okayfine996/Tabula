# JavaScript plugins

Copy a plugin directory into Tabula's application data `plugins` folder, then
open **Plugins** in the top bar. Tabula scans folders containing
`gpui-shell.json`. It shows the manifest before loading; script execution starts
only after choosing **Approve capabilities and load**.

The `sample-tools` plugin demonstrates the `tabula` host module:

- `registerCellFormatter` adds a column formatter to the result grid.
- `currentRows` reads at most the 1,000 rows in the currently displayed result.
- `maskRows` returns a masked copy of rows without changing the query result.
- `generateMockRows` creates up to 1,000 local sample rows from a schema.

The `agent-tools` plugin offers a tool to the AI agent. A script cannot be called
from outside, so it fetches its calls:

- `registerAgentTools` offers up to 8 tools, each with a `name`, a `description`
  and `parameters` (a JSON schema of an object). It works once.
- `nextAgentCall` waits for a call and resolves to `{ id, tool, arguments }`.
- `finishAgentCall(id, result, failed?)` gives back a result within 60 seconds.

The tools are off until the user turns them on under **AI assistant → Plugin
tools**, and the user confirms every call with all its arguments. A script runs
on the thread of the interface and is cut off after 5 seconds without an `await`.

The host module does not expose database credentials, connection settings,
filesystem access, or network access. A plugin that needs a system capability
must request it in its manifest and the user reviews that request before load.
