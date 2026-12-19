# Performance validation

## 2026-12-14 · 原生工作区验证

本次在 24 GB 内存的 Apple Silicon Mac 上验证，系统为 macOS 26.6.2，工具链为 Rust 1.98.0-nightly。每个场景使用独立的本地数据目录和临时数据库。下方 12 月 13 日的内容保留作历史记录。

### 构建和数据库

- `cargo fmt --all -- --check`、`git diff --check`、`cargo check --locked --all-targets`、`cargo build --locked` 和 `cargo build --release --locked` 通过。`cargo clippy --locked --all-targets --no-deps` 通过，仍有已有警告。
- `cargo test --locked --all-targets` 通过 92 项，10 项需要临时服务器的测试默认跳过。另行在本机临时启动的独立数据库上执行其中 9 项，全部通过。SQL Server 未做服务端联调。
- PostgreSQL 17.7、MySQL 8.4.13、MariaDB 11.4.14 分别完成连接、查询、分页和转储还原。覆盖带引号标识符、结构设计、手动事务、控制台与对象浏览会话隔离、复合外键、序列或自增字段等案例。Redis 7.4.2、MongoDB 8.0.5 和 ClickHouse 26.12 完成连接、命令或查询及分页测试。
- 复现外部测试时，先准备一次性数据库，设置对应的 `TABULA_TEST_<引擎>_URI` 再按引擎名过滤测试。例如 `cargo test --locked postgres_driver_live_connection -- --ignored` 使用 `TABULA_TEST_POSTGRES_URI`。三种转储往返测试需要另外设置 `TABULA_TEST_POSTGRES_DUMP_URI`、`TABULA_TEST_MYSQL_DUMP_URI` 或 `TABULA_TEST_MARIADB_DUMP_URI`。这些地址必须指向可丢弃的空测试库，测试会创建、修改和删除对象。Redis、MongoDB 与 ClickHouse 的引擎名分别为 `REDIS`、`MONGODB`、`CLICKHOUSE`。
- `cargo check --locked --all-targets --target <triple>` 通过 `x86_64-apple-darwin`、`x86_64-pc-windows-gnu`、`aarch64-pc-windows-gnullvm`、`aarch64-unknown-linux-gnu` 和 `x86_64-unknown-linux-gnu`。这些目标只检查编译。运行时验证和安装包仅覆盖 macOS ARM64。

### 操作验证

- 新建示例库后添加 492 张表。494 条 SQL 只显示一份可滚动的执行记录，滚到最后一项可见 `COMMIT`。对象树共 500 张表，输入 `co0492` 找到 `customer_order_0492`。验证了收起侧栏后 ⌘ P、上下选择、回车、Shift 加回车和 Esc。另用优化编译的筛选函数单独测量 500 张表、2 个视图和 100 个索引。预热 50 次后轮换 6 个搜索词测 3,000 次，中位数 44.71 微秒，P95 为 47.25 微秒。该测量不含键盘事件、GPUI 布局和绘制。
- 一批 7 条语句中，首个空 SELECT 保留列头，3 个表格合计返回 4 行，变更影响 3 行。第 5 条执行记录跳转到第 2 个表格，导出 CSV 和选区 TSV 的 3 行 2 列均与预期一致。另一批 47 个 SELECT 在窄窗口中跳到最后一项，导出值为 47。失败脚本显示第 2 条出错和原始 SQLite 错误。
- 在两个 SQL 标签间使用同一 SQLite 手动事务修改订单。分别验证回滚恢复原值、从表格底栏提交后可以查到新值、事务内禁止网格写回和退出前提醒。验证 900 × 600 下的表结构设计、字段与索引修改和失败后的重试。
- 导入文件、选区粘贴及部分导出验证直接将测试路径或测试文本传入应用回调，配合界面检查、SQL 回读与文件内容比对。系统文件选择器、系统剪贴板与输入法候选窗口未做完整自动化。用于注入测试动作的临时代码已移除，正常构建和发布包均未包含该工具。


### 发布构建实测

以下是单机观测值。查询时间来自本地查询历史，包含驱动生成结果的时间，未包含最终画面刷新。物理占用使用 `footprint -p` 采集，包含归属应用的图形资源，与 `ps` 的 RSS 口径不同。

| 场景 | 结果 |
| --- | --- |
| 新建进程，旧会话仅保留欢迎页，无连接 | 启动 10 秒时物理占用 79 MB |
| 首次进入自带示例，50 行查询结果可见 | 启动 6 秒时物理占用 201 MB，含 115 MB 图形内存 |
| SQLite 递归查询 10,000 行 × 20 列 | 1 列整数、19 列 `printf` 文本，16 ms，进程物理占用 213 MB |
| SQLite 递归查询 100,000 行 × 50 列 | 全部为整数，98 ms，结果可见，物理占用 404 MB |
| 关闭上述大表标签，保留第二个 SQL 标签 | 操作后约 0.2 秒为 291 MB，2.3 秒为 263 MB，5 秒为 263 MB，后续样本为 203 MB。三秒内可观察到回落，尚不能保证完全回收，RSS 仍然较高 |
| 取消四次交叉连接的 SQLite 聚合查询 | 三次分别为 74.4、67.5、80.8 ms。测量从启动 ⌘ . 辅助按键进程到历史库出现 `cancelled`，仅覆盖 SQLite |
| 100,000 行 × 50 列自动滚动 | 1 秒预热后 15 秒内请求 1,770 次更新。截图确认可见首行从第 1 行推进到第 600、1,324 和 1,771 行。关闭后原草稿 SHA-256 相同，未写入新布局 |

应用进程启动到观察到窗口的三次时间分别为 996.4、372.3、288.9 ms。每次都在独立数据目录中启动复制到测试应用包的发布二进制，通过原生按键 ⌘ K 打开命令面板，截图均显示已响应。第一次包含新复制二进制的首次加载。这个检查没有测量从 Finder 双击到可交互的精确时间，不能据此认定冷启动小于 800 ms。

滚动场景可用 `TABULA_PERF_SCROLL=1 TABULA_PERF_SCROLL_SECONDS=15 target/release/tabula` 重现。滚动请求使用当前测试面板自己的滚动句柄和重绘通知。请求次数不能换算为实际显示帧率，本次未确认持续 60 或 120 FPS。

### macOS 安装包

在 macOS ARM64 使用 cargo-packager 0.11.8 生成应用和 DMG。通过 `plutil -lint`、`codesign --verify --deep --strict`、`hdiutil verify` 和 SHA-256 校验。只读挂载 DMG 后，核对了二进制、图标和 Applications 链接。从挂载卷直接启动应用，确认示例查询返回 50 行并能用 ⌘ K 打开命令面板。当前包使用 ad hoc 本地签名，未使用 Developer ID，未公证。

---

## 2026-12-13 · 历史记录

Measurements below were collected on 2026-12-13 from the macOS ARM64 release build on a MacBook Pro with 24 GB RAM, running macOS 26.6.2. These are local measurements, not cross-platform guarantees.

## Startup and idle memory

- Instruments App Launch trace for `target/release/tabula` recorded the first Foreground lifecycle marker at 2.874 s in the trace. The app's first system-framework initialization marker was at 2.359 s, a 515 ms interval. This lifecycle marker is a startup proxy; it does not measure a user input event, and the trace recorder contributes overhead.
- The time profile showed the first `ts_query_new` samples about 226 ms after the Foreground marker. Restored SQL editors now defer installing their SQL highlighter for 250 ms, allowing the first frame to appear without compiling Tree-sitter queries.
- The latest release executable was launched on 2026-12-13 from a temporary app-bundle copy with a unique bundle identifier to avoid attaching to an older process. Its workbench appeared and restored the persisted 100,000 × 50 SQL editor draft; the connection remained disconnected, so this launch check does not verify result rendering or scroll performance. The verifier process was PID 7347 at launch; the original PID 85123 remained an older process.
- After moving dialect alias registration from `main` to the first successful database connection, a second App Launch trace recorded the first Foreground marker at 2.836 s on the trace clock and the system-framework initialization marker at 2.329 s (507 ms apart). The trace-clock timestamps include time before the process initialization marker, so 2.836 s must not be compared directly with the PRD's 800 ms target. The 507 ms initialization-to-Foreground interval is a promising proxy, but it does not measure the first user input event and cannot prove the TTI requirement. The first `ts_query_new` sample was at 3.099 s, about 264 ms after Foreground. The 38 ms difference in this interval from the previous trace is within run-to-run variation and does not establish an attributable startup improvement.
- A fresh App Launch capture of the current packaged executable, launched from a temporary bundle with a unique identifier, did not produce an exportable trace: Instruments reported `Document Missing Template Error`. The dedicated verifier process and recorder were stopped; no new startup measurement is inferred from this attempt.
- At 6 seconds after launching the release binary, macOS `footprint -p` reported 76 MB physical footprint. `ps` reported RSS of 111,264 KiB for that same process. The PRD's idle-memory target is met by the macOS physical-footprint measure; RSS is above 100 MB.
- A later observation of the currently running release process, after 4 h 22 min of uptime, reported 52 MB physical footprint and 14,992 KiB RSS. A second sample 3 seconds later remained at 52 MB and 14,992 KiB, with 0.0% CPU. Its recorded peak footprint was 205 MB. The accessibility service could not attach to this process, so its exact visible UI state is unknown; this is evidence that the long-running process can settle below 100 MB, not a controlled welcome-screen idle or post-query-close measurement.
- A subsequent sample of `./target/release/tabula` after 5 h 32 min uptime reported a 67 MB physical footprint and 17,664 KiB RSS; 8 seconds later it remained at 67 MB and 18,288 KiB RSS with 0.0% CPU. This process also had no confirmed visible UI state, so the observation does not establish the controlled idle or post-query-close target.
- On 2026-12-13, two long-running release processes were present. At 12 h 57 min uptime one reported 195 MB physical footprint, 37,024 KiB RSS, and 0.1% CPU; at 5 h 41 min another reported 67 MB physical footprint, 19,440 KiB RSS, and 0.0% CPU. The desktop accessibility bridge timed out before either window's state could be identified, so these samples cannot be classified as idle or query-loaded. They reinforce that an explicit UI-state-controlled memory measurement is still needed.

## Query-result materialization

- A local GUI check of the rebuilt macOS ARM64 release app on 2026-12-13 reproduced a result-binding defect: `SELECT 1 AS value` reported one row in the status bar while the results pane remained empty. Query completion now resolves the result owner by the originating SQL editor entity and commits that result into the owning query tab during the GPUI entity update. The rebuilt app displayed the one-row grid; switching Query 1 → Query 2 → Query 1 → Query 2 retained each tab's independent result state.
- The same release app rendered the synthetic 10,000 × 20 SQLite CTE result with a `Result 1 · 10000 rows` tab, column headers, and visible rows. The status bar reported 10,000 rows and 5 ms on this run. This confirms query-result rendering for that size but does not measure scroll FPS or 100,000 × 50 behavior.
- On the built-in MacBook Pro display, the release app materialized and rendered 100,000 × 50 synthetic SQLite values in 92–94 ms. Repeated large scroll jumps moved the visible window from the first rows through roughly row 8,900 while retaining visible row values and headers. This verifies large-grid data and virtual scrolling behavior, not sustained 60/120 FPS.
- A 20-second Instruments Animation Hitches capture during the large-grid interaction contained one Brown frame-lifetime duration of 27.88 ms, assigned to the built-in display (Display 1, reported maximum 120 Hz; active refresh rate not recorded). The duration exceeds nominal 60 Hz and 120 Hz intervals, but this single lifetime event and the empty `displayed-surfaces-per-second` table do not establish a dropped displayed frame or sustained FPS, nor distinguish scroll work from compositor scheduling.
- A later 12-second Animation Hitches recording was attempted while scrolling the 100,000 × 50 grid on the built-in display. The UI remained populated after a large vertical and horizontal scroll, but `xctrace export` failed with `Document Missing Template Error`, and the recording process did not finalize a usable trace before it was stopped. It provides no frame-time or FPS evidence.
- An additional saved large-grid Animation Hitches trace (`/tmp/tabula-large-grid-hitches-2.trace`) contains 471 frame-lifetime duration samples; 88 exceed 16.67 ms, with a 29.16 ms maximum. All 88 over-threshold samples are assigned to Display 1, whose device report lists a 120 Hz maximum but not the active refresh rate. A separate earlier note mentioned a 32.68-second capture with eight events, but its trace file is no longer present and its display assignment cannot be audited; it is excluded from the current performance conclusion.
- After the grid-render optimization that shares column-name storage across visible rows and uses a set for visible-column membership, the rebuilt macOS ARM64 release app rendered the synthetic 100,000 × 50 SQLite result in 92–97 ms with the expected headers and visible values. This is a correctness and materialization check, not a frame-rate measurement.
- Grid toolbar construction previously copied every cell in the selected range during each Workspace render, including renders triggered by grid interaction. Copy-range materialization now happens only when a Copy action is clicked, keeping potentially large clipboard preparation out of the scroll/render path. This source change compiles; it has not yet been compared with a presentation-rate trace.
- Plugin cell formatters are now resolved once per visible column during grid layout instead of searching the registered formatter list for every visible cell. This removes a per-cell linear scan (up to the 128-formatter host limit); formatting output is unchanged. The change compiles but has not been benchmarked with a presentation-rate trace.
- For result release, an earlier run measured about 328 MB before closing the 100,000 × 50 query tab, 294 MB about 2.5–3 seconds after close, and 176 MB in a later sample (130 MB reclaimable). A synchronized sampler on the rebuilt app recorded 313 MB until roughly 3.5 seconds after the close action, then 301 MB; at roughly 5 seconds it dropped to 187 MB and remained there for at least 4 seconds. The reduction is repeatable in direction, but process footprint did not fall within the PRD's three-second target. Treat that target as not met in this run.
- After changing reclamation requests to run at 100, 400 and 1,000 ms, a synchronized `ps` RSS sample on the rebuilt release app read 349.2 MB before close, remained at 349.2 MB through 2.6 seconds, then fell to 333.3 MB at 3.1 seconds. It remained at 333.3 MB through 8.7 seconds. RSS is not the macOS physical-footprint metric, so this does not by itself establish whether the PRD target passed.
- A follow-up synchronized `footprint -p` sample on the same release process read 313 MB with the 100,000 × 50 result open, then 169 MB in the first sample 0.04 seconds after closing its tab. The footprint remained 169 MB through 4 seconds and settled at 165 MB from 4.5 through 9.6 seconds. This run meets the PRD's three-second physical-footprint target; repeat runs are still needed to establish consistency.
- At the later 176 MB sample, the 10,000 × 20 result in Query 1 and the one-row result in Query 2 remained open. This full-app footprint is below the PRD's 250 MB single-connection 10,000-row ceiling on this machine, though the 100,000 × 50 result had been closed.
- `sqlite_materializes_ten_thousand_by_twenty_query_results` seeds and materializes 10,000 rows × 20 columns through the production SQLite driver. It passed in 0.07 s; `/usr/bin/time -l` reported a 35,536,896-byte maximum resident set for the isolated test process.
- This test does not initialize the GPUI window or render a grid, so its RSS is not a measurement of the complete application while a query result is open.
- `sqlite_materializes_one_hundred_thousand_by_fifty_query_results` seeds and materializes 100,000 rows × 50 integer columns through the production SQLite driver. Query materialization took 0.41 s; the isolated test process peaked at 239 MB physical footprint and 253,018,112 bytes RSS. This is a synthetic upper-scale data check, not a GPUI grid scrolling or full-app memory measurement.

## Cross-platform build checks

- On macOS ARM64, a fresh `cargo test --locked --all-targets` run on 2026-12-13 passed 49 tests; seven opt-in live database tests were ignored by default, with zero failures. The run includes URI parsing and secret-persistence checks, SQL splitting and write classification, SQLite CRUD/transactions/cancellation/schema metadata, import/export, query-result release, grid rendering/selection behavior, and 10,000 × 20 plus 100,000 × 50 result materialization. It does not exercise live external databases or the full interactive GUI performance acceptance criteria.
- In isolated Linux x64 and Linux ARM64 containers, `cargo check --locked --all-targets` passed at the time of that validation. In the isolated Linux ARM64 container, the prior full test run passed all 35 then-active tests; all seven opt-in live database tests were ignored. The schema-diff and execution-plan tests pass on macOS ARM64.
- On macOS ARM64, `CARGO_TARGET_DIR=/tmp/tabula-macos-x64-target cargo check --locked --all-targets --target x86_64-apple-darwin` passed for Intel Mac at the time of that validation. The Windows x64 GNU all-target check passed at the time using `CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_TARGET_DIR=/tmp/tabula-win-x64-lean cargo check --locked --all-targets --target x86_64-pc-windows-gnu`. The Windows ARM64 GNU-LLVM all-target check passed at the time with LLVM-MinGW 23.1.7 and its bundled AArch64 sysroot:

  ```sh
  PATH=/tmp/tabula-llvm-mingw/bin:$PATH \
  CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 \
  CARGO_TARGET_DIR=/tmp/tabula-windows-arm64-target \
  CC_aarch64_pc_windows_gnullvm=/tmp/tabula-llvm-mingw/bin/aarch64-w64-mingw32-clang \
  AR_aarch64_pc_windows_gnullvm=/tmp/tabula-llvm-mingw/bin/aarch64-w64-mingw32-llvm-ar \
  CARGO_TARGET_AARCH64_PC_WINDOWS_GNULLVM_LINKER=/tmp/tabula-llvm-mingw/bin/aarch64-w64-mingw32-clang \
  cargo check --locked --all-targets --target aarch64-pc-windows-gnullvm
  ```

  Cross-target checks compile platform-specific code and test targets but do not run Windows executables, Credential Manager, or native GUI sessions.

- After enabling `keyring`'s vendored libdbus, `cargo check --locked --all-targets` passed on macOS ARM64, Intel macOS, Windows x64 GNU, Windows ARM64 GNU-LLVM, Linux x64 GNU, and Linux ARM64 GNU. Zig 0.14 then built optimized Linux release executables for x64 and ARM64. The Linux cross builds set `RUST_FONTCONFIG_DLOPEN=1` because the Mac host has no Linux fontconfig sysroot; the Ubuntu package workflow installs `libfontconfig1-dev` and uses its normal linked configuration. Jammy XCB/XKB runtime and development packages were extracted under `/tmp` to provide target link libraries. `llvm-readelf` confirmed ELF64 PIE outputs for x86-64 and AArch64 with the expected Linux dynamic loaders and XCB/XKB/libc dependencies; libdbus is statically linked. The binaries were not run on Linux, so Linux GUI startup, runtime library loading and Secret Service behavior remain unverified. The earlier isolated Linux container checks documented above predate the rendering optimization.
- Fresh all-target compile checks of the current worktree passed for macOS ARM64, macOS Intel, and Windows x64 GNU. Linux x64/ARM checks could not start their C dependencies because `x86_64-linux-gnu-gcc` / `aarch64-linux-gnu-gcc` are absent; an attempted Zig `CC` shim did not satisfy `aws-lc-sys`'s archive build. Windows MSVC compilation lacks the Windows SDK (`windows.h`), and Windows ARM lacks LLVM-MinGW in the active PATH. These are host toolchain limitations; no Rust source diagnostics were emitted for those failed targets. Native Windows/Linux CI jobs exist in `.github/workflows/package.yml`, but no current CI run was available to query.
- Fresh current-worktree cross-target checks on 2026-12-13 passed for Windows x64 GNU and Windows ARM64 GNU-LLVM (`LLVM-MinGW 23.1.7`), each with `cargo check --locked --all-targets`. The Windows ARM64 check used its bundled AArch64 sysroot and compiler wrappers under `/tmp/tabula-llvm-mingw`. These checks compile platform-specific code and test targets; they do not run Windows binaries, Credential Manager, or native GUI sessions.
- A fresh current-worktree check for Intel macOS (`x86_64-apple-darwin`) also passed `cargo check --locked --all-targets` on 2026-12-13. It emitted existing dependency/vendor and unused feature warnings; no Tabula compilation errors were reported.

## Live PostgreSQL, MySQL and MariaDB checks

- The opt-in `postgres_driver_live_connection_query_and_paging_smoke`, `mysql_driver_live_connection_query_and_paging_smoke`, and `mariadb_driver_live_connection_query_and_paging_smoke` tests passed against disposable PostgreSQL 16, MySQL 8.0 and MariaDB 11.4 containers on loopback. Each verified connection/ping, filtered paging, and filtered row counting. `mariadb://` URI parsing also has a unit test confirming it selects the MySQL-family driver.
- The live checks also verify Boolean values map to `DbValue::Bool`, MySQL-family `TINYINT` values map to `DbValue::Int`, and PostgreSQL `SMALLINT` / `INTEGER` values map to `DbValue::Int`. They caught two result-decoding defects: SQLx's MySQL bool decoder accepts integer values, causing `COUNT(*) = 1` to be represented as `DbValue::Bool(true)`, and PostgreSQL small integers were not decoded. Both driver mappings now pass against the live servers. The temporary containers are removed after verification.
- These checks cover the driver calls in the smoke test; they do not replace broader compatibility testing across server versions, TLS modes, authentication plugins, or schemas.

## Live Redis check

- The opt-in `redis_driver_live_connection_and_key_paging_smoke` test passed against a disposable Redis 7 container bound to loopback. It verified connection/ping, key catalog listing, string-key paging, decoded key/type/value cells, and row count. The temporary container was removed after verification.
- The check covers one Redis string key on an unauthenticated local server; it does not exercise Redis Cluster, TLS, ACL authentication, or other key types.

## Live ClickHouse check

- The opt-in `clickhouse_driver_live_connection_query_and_paging_smoke` test passed against a disposable ClickHouse 25.3 container bound to loopback. It verified authenticated HTTP connection/ping, table catalog listing, filtered and ordered paging, decoded integer/text cells, and filtered row counting. The temporary container was removed after verification.
- The check uses a temporary in-memory table and basic password authentication; it does not exercise ClickHouse Cloud, TLS, distributed tables, or larger result sets.

## Live MongoDB check

- The opt-in `mongodb_driver_live_connection_and_document_paging_smoke` test passed against a disposable MongoDB 7 container bound to loopback. It verified connection/ping, collection catalog listing, filtered and ordered document paging, integer/text decoding, and filtered document counting. The temporary collection and container were removed after verification.
- The check uses a standalone unauthenticated local server and simple documents; it does not exercise replica-set discovery, sharding, TLS, or authentication mechanisms.

## SQL Server live check

- `sqlserver_driver_live_connection_query_and_paging_smoke` is available as an opt-in test and covers connection/ping, table catalog listing, filtered paging, Unicode text and integer decoding, and filtered row counting. It was not run here because starting the available official SQL Server container requires accepting Microsoft's container EULA.

## File import coverage

- Six `import::tests` cover UTF-8 BOM/quoted CSV and GBK decoding, JSON field union and exact large-integer preservation, decimal type inference, generated-column mapping and SQL Server Unicode literals, duplicate mapping rejection, failed-row CSV numbering, and SQLite conflict-replacement import through the production driver. All six pass on macOS ARM64 and Linux ARM64; all importer tests compile in the Linux x64, Windows x64, Windows ARM64, and Intel Mac all-target checks.

## SQL restore coverage

- Two `restore::tests` run restores through the production SQLite driver. They verify statement streaming with semicolons inside quoted values/comments and progress counts, plus Safe Mode rejection of a destructive statement. Both pass on macOS ARM64 and Linux ARM64 and compile in the Linux x64, Windows x64, Windows ARM64, and Intel Mac all-target checks. Restore remains statement-streamed: the UI pre-scans the file before execution and prompts if it contains destructive SQL; callers that skip this pre-scan can have earlier statements committed before the per-statement guard stops at a later destructive statement.

## ER diagram namespace handling

- Two `db::erd::tests` verify deterministic table ordering, same-namespace relationship inclusion, and exclusion of external foreign keys when a same-named local table exists. Both pass on macOS ARM64 and Linux ARM64. The ERD builder now receives the active namespace so it can avoid drawing a cross-schema foreign key to an unrelated local table.

## Schema synchronization coverage

- Three `db::schema_diff::tests` verify PostgreSQL type/add-column/index SQL quoting, foreign-key schema remapping from source to target, and retaining target-only columns and indexes without destructive drops. All three pass on macOS ARM64. The implementation intentionally reports primary-key constraint changes for manual review.

## Execution plan coverage

- Three `db::explain::tests` verify read-only single-statement plan generation, PostgreSQL JSON plan tree rendering with estimated/actual metrics, MySQL access details, SQLite parent-child plan rendering, and expensive-scan detection. SQL Server clustered index scans are now highlighted alongside sequential, table, and collection scans.

## Read-only and Safe Mode coverage

- Eight `db::sql_splitter::tests` cover SQL statement splitting, WHERE-fragment validation, bounded versus unbounded UPDATE/DELETE behavior, and dialect-specific side-effect forms including PostgreSQL `EXPLAIN ANALYZE`, MySQL executable comments/`OUTFILE`, ClickHouse `SYSTEM`, and SQLite writable PRAGMAs. All eight pass on macOS ARM64. The latest Linux and Windows cross-target checks predate the subsequent credential transaction changes and test additions.

## Encrypted configuration sync coverage

- Four `config::sync::tests` verify AES-GCM bundle round trips, per-write random salt and nonce, absence of plaintext secrets, rejection of wrong passphrases and modified ciphertext, validation of short passphrases and malformed field sizes, and best-effort restoration reporting. Two `config::keyring::tests` cover credential transaction serialization and copied-credential rollback attempting every secret while reporting failures. All six pass on macOS ARM64. They exercise the crypto envelope, rollback helpers, and transaction lock directly; Keychain-backed cross-device import/export still requires platform-level testing.

## Privacy and outbound requests

- A source/dependency audit found no analytics, crash-reporting or telemetry SDK. `reqwest` is used only by the configured ClickHouse database driver and the AI SQL assistant. The assistant request is user-triggered, sends only the selected SQL or the statement at the cursor, and does not execute the returned suggestion. This is a static code audit; it does not replace runtime packet capture or review of other user-configured database connections.

## Remaining runtime checks

- An opt-in startup diagnostic now prints `TABULA_STARTUP_RENDER_TREE_READY_MS` when the Workspace render tree has been built (`TABULA_STARTUP_TRACE=1`). A direct release-binary launch on this Mac reported 381.1 ms. This timestamp is before layout, display presentation, and input-readiness confirmation, so it is a startup proxy and does not establish the PRD's interactive TTI target. The trace is disabled by default.
- A fresh 5-second Instruments `App Launch` capture of the current release binary exported successfully. Its lifecycle table contains system-interface initialization (6.16 ms), static runtime initialization (2.02 ms), and AppKit launch callbacks, but no foreground-ready or user-input event. Instruments terminated the launched process with SIGKILL at the time limit. The capture confirms the current launch path is inspectable, but it does not measure interactive TTI.
- A follow-up Linux runtime check could not reach the existing Docker daemon: `docker ps`, image listing and `docker exec tabula-linux-arm64-check ...` all remained pending without output and were stopped. This Mac host also has no `Xvfb`, `qemu-aarch64`, `qemu-x86_64`, or Podman executable. The cross-built Linux binaries therefore remain compile/link verified only; this attempt did not test native startup. The Docker Unix socket accepted no response within a 3-second HTTP `_ping`; `docker desktop start` reported “already running,” while `docker desktop status` reported it could not retrieve engine status. The existing containers were not restarted.
- A 10-second `Game Performance Overview` capture attached successfully to the packaged macOS process (PID 85123) and ran for 10.92 seconds. Its table of contents includes Metal per-frame metric schemas, but the exported per-frame metric and interval tables contain schema metadata only and no samples. No scroll input was active during this capture, so it provides no scrolling frame-rate evidence and is not used to infer FPS.
- A 10-second `Metal System Trace` also attached to packaged PID 85123 and finalized successfully. The trace exposes `display-surface-swap`, `displayed-surfaces-interval`, `display-vsyncs-interval`, and `displayed-surfaces-per-second` tables, but all exported tables contained schemas only and no events while the process was idle. This is a candidate capture path for actual presentation-rate validation once the 100,000 × 50 grid is active and being scrolled; this idle run is not an FPS result.
- On 2026-12-13, a temporary copy of the latest packaged macOS release with an isolated bundle identifier launched and rendered the complete Tabula workspace. The saved Query 2 draft contained the recursive SQLite query for 100,000 × 50 rows, but the isolated copy's Example SQLite connection was disconnected. This confirms the packaged UI starts and displays the draft; the query was not rerun in this copy, and no current-build result-grid or scrolling measurement was obtained.
- A fresh desktop-control attempt found the main Tabula app and both verifier bundles running, but attaching the UI bridge to the main app timed out twice. The RenderVerifier accessibility tree was readable, but it had no active database-backed result grid to scroll. No input or scroll workload was therefore driven, and this attempt adds no FPS evidence.
- A renewed inspection of the RenderVerifier can read its accessibility tree and screenshot, including the saved 100,000 × 50 SQL draft. CUA coordinate clicks returned `noWindowsAvailable`; clicking the first accessible button and sending the query shortcut did not activate the connection or query controls. The window therefore remained disconnected and could not produce a result grid for the Metal System Trace capture.
- macOS ARM64 release 包已手动验证 100,000 × 50 查询在当前 Query 标签完成后立即显示结果网格，无需切换标签；状态栏和查询日志均显示 100,000 rows，示例查询耗时约 91 ms。此项验证结果显示与计数，不代表滚动帧率达标。
- 纵向滚动路径由虚拟列表自行更新可见行，Workspace 仅在横向滚动改变可见列窗口时重绘；每次网格渲染预先计算当前可见列的索引、冻结状态和列宽，让每个可见行只访问这些单元格，并避免每个可见单元格重复按列名查冻结状态和宽度。release 检查与 macOS ARM64 打包通过。该列访问优化未单独进行滚动 trace 对比，不能据此宣称 FPS 提升或帧时间改善。
- `src/ui.rs` 10:15 的网格实现现已与最新 Cargo 配置一起重新执行 release 构建及 macOS ARM64 打包。11:13:57 的 `target/release/tabula` 和 `.app` 内可执行文件均为 115,471,456 bytes，SHA-256 一致；11:14:23 生成的 35,764,264-byte DMG 通过 `hdiutil verify`，SHA-256 为 `6ab7d89e08411b9f7366fdfb6722f2cae54f723ee1e9068af00e349b99163b31`。现存滚动 trace 最晚于 09:50 采集，早于 10:15 的列宽/冻结状态预计算，不能用于评价这次改动后的滚动表现。
- A fresh `cargo check --locked --all-targets` on the current macOS ARM64 worktree passed. It emitted existing warnings from vendored QuickJS/RSA code and unused crate feature attributes; no Tabula compilation errors were reported. The checked release executable and packaged `.app` executable still have matching SHA-256 `64b0b4d4a16784090adf0beff8ded0f665a5d214fbb701ddb52ba6d8ff05b143`; the DMG checksum matched the recorded value and `hdiutil verify` passed.
- 静态检查 `gpui-fast 0.1.20` 的 `UniformListSizingBehavior::Infer` 实现确认：虚拟行列表只测量一个代表行，再用该行高度乘以列表项数计算内容高度；它不会在 sizing 阶段遍历十万条结果行。当前没有 sizing 阶段全表测量的证据，因此保留现有 Infer 行为。
- A 15-second Animation Hitches trace was collected with the 100,000 × 50 result open while moving the horizontal window through columns 16–20. After resolving Instruments XML references, it contains 367 frame-lifetime duration samples spanning 15.51 s; 17 exceeded 16.67 ms and the maximum was 29.02 ms. All 17 events are assigned to Display 1 (built-in; maximum capability 120 Hz, active refresh not recorded). Render durations peaked at 6.14 ms, frame-wait at 14.55 ms and GPU at 4.73 ms. The `displayed-surfaces-per-second` table was empty, so this duration series cannot establish dropped displayed frames or sustained FPS. The trace is available at `/tmp/tabula-scroll-optimization.trace` on the measurement machine.
- A follow-up 20-second Animation Hitches trace included active vertical and horizontal scrolling; the result view advanced to rows 149–156 and columns 42–46. Resolving Instruments XML references yields 1,393 frame-lifetime samples spanning 13.10 s: 226 were at or under 8.33 ms (16.2%), 775 were between 8.33 and 16.67 ms, and 392 exceeded 16.67 ms (28.1%); 72 exceeded 25 ms and the maximum was 28.36 ms. The long-duration events were assigned to Display 1 (384) or Display 2 (8); actual refresh rates were not recorded. Render events averaged 3.18 ms (p95 5.26 ms, max 6.17 ms); frame-wait events averaged 6.10 ms (p95 9.54 ms, max 12.77 ms); GPU events averaged 2.50 ms (p95 3.90 ms, max 4.67 ms). Frame-lifetime event spacing had a 7.86 ms median, 9.41 ms mean, 19.78 ms p95 and 70.21 ms maximum; this event cadence is not presented FPS. The `displayed-surfaces-per-second` table was empty, so this capture cannot establish dropped frames or sustained FPS. The trace is available at `/tmp/tabula-vertical-scroll.trace` on the measurement machine.
- A 20-second follow-up intended to isolate vertical scrolling exported 1,093 frame-lifetime samples, 1,094 render events, 1,094 GPU events and 1,093 frame-wait events after resolving references. The UI advanced from roughly row 149 to row 625; the visible columns also drifted slightly, so this is predominantly vertical, not perfectly isolated. Of the lifetime samples, 178 (16.3%) were at or under 8.33 ms, 604 were between 8.33 and 16.67 ms, and 311 (28.5%) exceeded 16.67 ms; 20 exceeded 25 ms and the maximum was 28.45 ms. The long-duration events were assigned to Display 1 (300) and Display 2 (11); the device report gives these maximum capabilities as 120 and 160 Hz respectively, not their active refresh rates. Render durations averaged 2.88 ms (p95 4.48 ms, max 11.15 ms), frame-wait durations averaged 6.05 ms (p95 9.15 ms, max 11.34 ms), and GPU durations averaged 2.44 ms (p95 3.50 ms, max 7.09 ms). The trace contains no displayed-surfaces-per-second or display-surface-queue samples, so these frame-lifetime durations cannot establish presented FPS. Trace: `/tmp/tabula-vertical-only.trace`.
- Re-exporting `/tmp/tabula-vertical-only.trace` shows `device-display-info` entries for Built-In Display 1 (maximum 120 Hz) and external-0 (maximum 160 Hz). Its `display-vsyncs-interval`, `displayed-surfaces-interval`, and `display-surface-queue` tables contain schemas but no events. `system_profiler` currently reports the connected RV200 Ultra running at 120 Hz; this current mode does not prove the older trace's active refresh rate or identify which display presented the scroll window.

- The 100,000 × 50 scrolling target still needs repeatable presented-frame measurement on a fixed 60 Hz display and a confirmed 120 Hz mode. Existing Hitches traces predate the 10:15 source change; the 11:13 release rebuild changed the Cargo feature graph but did not change `src/ui.rs`. Resolving references shows 17/17 horizontal-scroll, 392/392 mixed-scroll, and 311/311 predominantly vertical frame-lifetime durations above 16.67 ms have display assignments, but the actual refresh rate is unknown and none of the traces produced presented-surfaces-per-second samples. These are long frame-lifetime durations, not a measured FPS series or proof of dropped displayed frames for either code version. The current traces do not attribute their largest durations to horizontal invalidation or another source; repeatable display-linked capture of the current release build is still needed.
- The close-tab cleanup clears result ownership and requests best-effort allocator reclamation on macOS/Linux. The latest controlled macOS physical-footprint sample fell from 313 MB with a 100,000 × 50 result open to 169 MB 0.04 seconds after close, meeting the three-second target; repeat runs are still needed to verify consistency. A separate RSS sample fell much less, so use `footprint` for macOS target comparisons.

- An opt-in scroll workload is available with `TABULA_PERF_SCROLL=1`. It creates a synthetic 100,000 × 50 result grid and requests virtual-list scroll updates at an 8 ms default interval; `TABULA_PERF_SCROLL_SECONDS` (1–300, default 20) and `TABULA_PERF_SCROLL_INTERVAL_MS` (4–100, default 8) control duration and update cadence. It is disabled in normal launches and uses in-memory fixture data. The 2026-12-13 smoke run completed 3,527 update iterations in 31.1 s at a configured 30 s duration. This is a count of harness update/scroll requests, not rendered or presented FPS.
- A 60 s harness run was captured with Instruments Metal System Trace attached to its process. The trace includes the target process, but `displayed-surfaces-per-second` and `displayed-surfaces-interval` exports contain schema metadata only. A separate launch-based Metal trace had the same absence of presentation samples. Therefore neither run measures the scrolling display rate. A 20 s Animation Hitches launch capture did not finalize a usable trace; Instruments export reported `Document Missing Template Error`, and the recorder and its child process were stopped. The desktop accessibility bridge also timed out attaching to the benchmark app, preventing visual confirmation that the fixture window was actively presented during capture.
- Harness reproduction: build the release binary, then start `TABULA_PERF_SCROLL=1 TABULA_PERF_SCROLL_SECONDS=60 TABULA_PERF_SCROLL_INTERVAL_MS=8 target/release/tabula` and attach Instruments Metal System Trace to that process after the fixture marker appears. Export `/trace-toc/run/data/table[@schema="displayed-surfaces-per-second"]`; accept a frame-rate result only when the export contains measurement rows. A schema-only export is inconclusive and must not be treated as FPS evidence.
- The harness initially called `cx.notify()` after every strict list-scroll request, forcing a full Workspace invalidation that the production vertical-scroll path does not use; this extra invalidation has been removed. The rebuilt release executable completed an opt-in 100,000 × 50 run and a 15-second attached Metal System Trace (`/tmp/tabula-scroll-no-workspace-notify.trace`) on 2026-12-13. Its `displayed-surfaces-per-second` export still contains only schema metadata and no measurements. Thus the harness now follows the list's own scroll invalidation path more closely, but actual presentation FPS remains unverified; the desktop accessibility bridge still times out on this process, so the on-screen/presented state could not be confirmed.
- A 20-second Animation Hitches recording attached to the same harness process did not finalize at its requested time limit. The recorder continued writing until stopped, and its temporary trace reached 9.8 GB; that incomplete trace was removed and is not usable frame-time or FPS evidence.
- A 10-second Game Performance recording attached to the harness also continued writing after its requested time limit and reached 1.6 GB without finalizing. The incomplete trace was removed. This template is not a usable capture path in the current environment.

## PRD acceptance evidence status as of 2026-12-13

| PRD target | Current evidence | Status |
| --- | --- | --- |
| Cold launch to interactive workspace under 800 ms | Latest proxy measured 507 ms from system initialization to the Foreground marker; no input-readiness marker exists, and Instruments adds overhead. | Not proven |
| Idle physical footprint under 100 MB | A controlled six-second sample once measured 76 MB, but current long-running samples lack confirmed UI state and vary from 52–195 MB. | Inconclusive |
| 10,000-row query under 250 MB | The 176 MB sample included a 10,000 × 20 result and a one-row result after closing the 100,000 × 50 result; it was not isolated to a single connection. | Partial evidence |
| Release result memory within three seconds after closing its tab | One synchronized physical-footprint run fell from 313 MB to 169 MB 40 ms after close; a different run did not. | Met once; repeatability unproven |
| 100,000 × 50 grid at 60/120 FPS without blanking or dropped frames | Several interactive traces contain long frame-lifetime durations, but no trace has display presentation samples tied to a known active refresh rate. Current synthetic harness captures also yield schema-only presentation tables. | Not proven |
| No UI blocking during network/query/export work; cancellation within one second | Database, export, and file work use the Tokio runtime and cancellation tokens/native driver cancellation paths. No end-to-end interactive latency measurement is recorded. | Implementation present; timing unverified |
| No sensitive telemetry | Static source audit found no telemetry/crash-reporting SDK and documents the user-triggered AI SQL data path. No runtime packet capture is recorded. | Static audit only |
| 500-object tree search under 50 ms | Object rows use a virtual list and filtering precedes row construction; no 500-object latency measurement is recorded. | Not proven |

## Reproduction commands

```sh
cargo test --locked --all-targets sqlite_materializes_ten_thousand_by_twenty_query_results -- --nocapture
/usr/bin/time -l target/debug/deps/tabula-<test-hash> db::sqlite::tests::sqlite_materializes_ten_thousand_by_twenty_query_results --exact --nocapture
xcrun xctrace record --template 'App Launch' --output /tmp/tabula-app-launch.trace --time-limit 5s --no-prompt --launch -- target/release/tabula
xcrun xctrace record --template 'Metal System Trace' --output /tmp/tabula-scroll-present.trace --time-limit 20s --no-prompt --attach <tabula-pid>
xcrun xctrace export --input /tmp/tabula-scroll-present.trace --xpath '/trace-toc/run/data/table[@schema="displayed-surfaces-per-second"]' --output /tmp/tabula-presented-fps.xml
footprint -p <pid>
```

For the Metal capture, keep the 100,000 × 50 result grid actively scrolling for the recording window. The exported `Count` rows in `displayed-surfaces-per-second` are display presentations per second; discard captures where that table contains schema metadata only.
