# Specs

- [Navicat Premium Parity PRD](navicat-parity-prd.md) — Feature parity matrix, non-cloud scope, and acceptance criteria for turning Tabula into an open-source Navicat Premium.
- [Navicat Premium Parity Implementation Plan](navicat-parity-impl-plan.md) — Dependency-ordered milestones (M0–M9), touched modules, and verification gates.
- [Database Engine Architecture](database-engine-design.md) — One directory per database engine, the `Engine` and `Dialect` contracts, and the migration away from matching on `DatabaseKind`.
- [Product Release](product-release-prd.md) — Requirements for a public release, the release gate, and the steps only the owner can take.
- [AI Assistant and Agent PRD](ai-modes-prd.md) (Chinese) — The two AI modes: what each one is for, requirements, the Agent's permission levels (schema only, read, read & write), privacy and milestones, including the plan for M6–M10 (references, charts, attachments, skills, Redis, MongoDB, external agents over ACP and plugin tools). Draft, waiting for review.
- [AI Foundation Design](ai-foundation-design.md) (Chinese) — Design of AI milestone M1: streaming replies, saved model configurations, automatic table selection, the credential check and the check of table and column names. Draft, waiting for review.
- [AI Foundation Implementation Plan](ai-foundation-impl-plan.md) (Chinese) — Build order, tasks and exit criteria for AI milestone M1.
- [AI Inline Assistant Design](ai-inline-design.md) (Chinese) — Design of AI milestone M2: proposals inside the SQL editor and the filter, consent, and the send log.
- [AI Inline Assistant Implementation Plan](ai-inline-impl-plan.md) (Chinese) — Build order, evidence and open checks for AI milestone M2.
- [AI Agent Design](ai-agent-design.md) (Chinese) — Design of AI milestone M3: an agent that looks at structures and plans in steps, its permissions, limits and own connection.
- [AI Agent Implementation Plan](ai-agent-impl-plan.md) (Chinese) — Build order and open checks for AI milestone M3.
- [AI Agent Data Design](ai-agent-data-design.md) (Chinese) — Design and status of AI milestone M4: read-only queries that the database enforces, permission levels, confirmation rules, long and saved conversations.
- [AI Agent Write Design](ai-agent-write-design.md) (Chinese) — Design and status of AI milestone M5: writes that the user confirms one by one, transactions, unexpected row counts and the switch for production.
- [AI Agent References and Charts Design](ai-agent-show-design.md) (Chinese) — Design and status of AI milestone M6: pointing at tables and SQL with `@`, and charts drawn from query results.
- [AI Agent Attachments and Skills Design](ai-agent-files-design.md) (Chinese) — Design and status of AI milestone M7: files and pictures with a question, and skills that the user turns on.
- [AI Agent for Redis and MongoDB Design](ai-agent-nosql-design.md) (Chinese) — Design and status of AI milestone M8: reading keys and documents with a list of allowed commands and limits.
- [External Agents Design](ai-agent-external-design.md) (Chinese) — Design and status of AI milestone M9: running a conversation with an agent of another vendor over ACP, with only the tools of Tabula.
- [AI Foundation Review](ai-foundation-review.md) (Chinese) — Findings of the M1 review, the backlog and what still has to be checked with real services.
