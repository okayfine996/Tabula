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

The host module does not expose database credentials, connection settings,
filesystem access, or network access. A plugin that needs a system capability
must request it in its manifest and the user reviews that request before load.
