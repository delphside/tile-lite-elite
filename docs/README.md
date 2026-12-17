# Tile Lite Elite docs

The documentation for Tile Lite Elite, in four numbered groups, each covering
one scope. The numbers are Tile Lite Elite's range, `4.x.y`, in the
programme-wide numbering
([1.5](https://github.com/delphside/programme/blob/main/docs/1.5-writing-documents.md#each-range-covers-one-scope)).

## I need to

| Task | Read |
| --- | --- |
| set up a development machine | [4.3.1 Setup](4.3.1-setup.md) |
| build a production or rehearsal host | Infrastructure's [6.3.4](https://github.com/delphside/infrastructure/blob/main/docs/6.3.4-hosts.md#building-a-host), then [4.3.8 Building a host](4.3.8-building-and-maintaining-a-host.md#building-a-host) |
| run it locally | [4.3.2 Development](4.3.2-development.md) |
| test or release | [4.3.3 Testing, CI and release](4.3.3-testing-ci-and-release.md), and the test policy in [1.9](https://github.com/delphside/programme/blob/main/docs/1.9-testing-standards.md) |
| roll back, ship an emergency change or diagnose a failing step | [4.3.6 When a release goes wrong](4.3.6-when-a-release-goes-wrong.md) |
| operate production | [4.3.4 Production environment and operations](4.3.4-production-environment.md) |
| read the logs or respond to an alarm | [4.3.14 Logging, monitoring and alerting](4.3.14-logging-monitoring-and-alerting.md) |
| take, check or restore a backup | [4.3.9 Backups and restores](4.3.9-backups-and-restores.md) |
| raise, plan or ship a change | [1.2 The change lifecycle](https://github.com/delphside/programme/blob/main/docs/1.2-change-lifecycle.md), and the one-page rules in [`CLAUDE.md`](../CLAUDE.md) |
| find a script | [4.3.0 Tools](4.3.0-tools.md) for the application's, [1.1 Programme tooling](https://github.com/delphside/programme/blob/main/docs/1.1-programme-tooling.md) for the programme's |
| look up a value | [4.4 Reference](#44-reference) |
| find where a fact lives, before writing it | [4.1.6 Document map](4.1.6-document-map.md) |
| write or change a document | [1.5 Writing documents](https://github.com/delphside/programme/blob/main/docs/1.5-writing-documents.md) |
| see what is in flight | [4.1.5 Work in progress](4.1.5-work-in-progress.md) |

## 4.1 Overview

- [4.1.0 Rules](4.1.0-rules.md) — the decisions about how the service
  behaves, cited by ID from tests and commits
- [4.1.1 Architecture](4.1.1-architecture.md) — system overview, deployment
  topology, guiding principles and roles
- [4.1.2 Components and interactions](4.1.2-components-and-interactions.md) —
  the move sequence diagram and its notes
- [4.1.3 Technology decisions](4.1.3-technology-decisions.md) — why Axum,
  SQLite, Dioxus and the rest
- [4.1.4 Roadmap](4.1.4-roadmap.md) — what the minimum viable product (MVP)
  holds, what has been built since, and what is left for v1 and later
- [4.1.5 Work in progress](4.1.5-work-in-progress.md) — what is in flight,
  generated from the issues
- [4.1.6 Document map](4.1.6-document-map.md) — every heading in `docs/`,
  generated, for finding where a fact belongs

## 4.2 Functional design

- [4.2.0 Design map](4.2.0-design-map.md) — the Container and Component views,
  generated
- [4.2.1 Rules engine design](4.2.1-rules-engine.md) — whether a move is
  legal and what it scores
- [4.2.2 Rules engine modules and types](4.2.2-rules-engine-implementation.md)
  — the modules and types of `rules-shared`
- [4.2.3 Engine interface](4.2.3-engine-interface.md) — the trait an engine
  implements, and how the server runs one
- [4.2.4 Persistence](4.2.4-persistence.md) — what is persisted and where, and
  how long games are kept (the tables are [4.4.2](4.4.2-database-schema.md))
- [4.2.5 Authentication and player recognition](4.2.5-authentication.md) —
  players, sessions, passwords and email
- [4.2.6 Authentication and invitation examples](4.2.6-authentication-examples.md)
  — worked request and response walkthroughs
- [4.2.7 Seats and invitations](4.2.7-authentication-and-invitations.md) — how
  seats are claimed and a waiting game's roster is managed
- [4.2.8 Engine performance](4.2.8-engine-performance.md) — what the engine's
  search costs, and where in a game the work falls

## 4.3 Development and operation

- [4.3.0 Tools](4.3.0-tools.md) — what the owner runs by task, and every
  script that acts on the application
- [4.3.1 Setup](4.3.1-setup.md) — one-time: the development machine, cloud
  sessions and troubleshooting the build
- [4.3.2 Development](4.3.2-development.md) — running services locally,
  building, resetting local state
- [4.3.3 Testing, CI and release](4.3.3-testing-ci-and-release.md) — what
  to type to take a change from a commit to production
- [4.3.4 Production environment and operations](4.3.4-production-environment.md)
  — the running system: container topology, secrets, admin CLI, inspecting
  the database and changing production configuration
- [4.3.5 Word lists and dictionaries](4.3.5-word-lists-and-dictionaries.md) —
  how a published word list becomes the trie the engine searches, and the
  runbooks for changing the mature list or the denylist
- [4.3.6 When a release goes wrong](4.3.6-when-a-release-goes-wrong.md) —
  rolling back, an emergency change, the read-only diagnostics and what to do
  when a release step fails
- [4.3.7 How testing and release work](4.3.7-how-testing-and-release-work.md)
  — the environments, the tests, CI, version numbers, how Turpin ships an
  image, what `verify.sh` checks and how a change is merged
- [4.3.8 Building and maintaining a host](4.3.8-building-and-maintaining-a-host.md)
  — building this application's stack on a production or rehearsal host,
  and keeping the application current
- [4.3.9 Backups and restores](4.3.9-backups-and-restores.md) — the manual
  backup, pre-deploy snapshots, the nightly offsite copy, checking them,
  restoring and drilling a restore, and replacing or wiping production's
  database
- [4.3.10 Benchmarking](4.3.10-benchmarking.md) — measuring the engine's
  performance, and reading a run
- [4.3.11 Benchmark run](4.3.11-benchmark-run.md) — the runbook for the
  `benchmark-run` activity on rehearsal and production
- [4.3.12 The fallback deploy](4.3.12-the-fallback-deploy.md) — how
  `deploy.sh` ships an image, and rolling a host back from its first Turpin
  deploy; retires with the fallback
- [4.3.13 Branches](4.3.13-branches.md) — steps 1.8 to 1.10 of 4.3.3's
  pipeline: keeping a release branch current, landing a branch on `main` and
  deleting it
- [4.3.14 Logging, monitoring and alerting](4.3.14-logging-monitoring-and-alerting.md)
  — what production logs, its metrics and alarms, and responding to an alarm

## 4.4 Reference

- [4.4.1 Configuration](4.4.1-configuration.md) — environments, environment
  variables, rate limits, infrastructure configuration and the versioning
  scheme
- [4.4.2 Database schema](4.4.2-database-schema.md) — the tables and columns
- [4.4.3 API schema](4.4.3-api-schema.md) — every HTTP and WebSocket endpoint
  and data transfer object
- [4.4.4 `snapshot_json` schema](4.4.4-snapshot-json-schema.md) — the
  authoritative game-state JSON blob's shape
- [4.4.5 Data dictionary](4.4.5-data-dictionary.md) — where each game field
  lives across the snapshot, the database and the transfer objects, and its
  kind
- [4.4.6 Client-local storage](4.4.6-client-local-storage.md) —
  `StoredAuth` and chat watermarks kept on the device
- [4.4.7 Log events](4.4.7-log-events.md) — every event the server writes, the
  field names the whole log uses, and the schema a test compares the code
  against

## Folders

- [`diagrams/`](diagrams/README.md) — the sources of the pre-rendered
  diagrams, and the diagram conventions
- [`design-map/`](design-map/) — the model that 4.2.0 is generated from

## The programme's documents

The processes, the tooling and Tile Lite Elite's records are in the
[programme repository](https://github.com/delphside/programme). Where this
repository holds its pinned copy and where to read the records is
[4.3.1](4.3.1-setup.md#the-two-copies-of-the-programme).

- [1.0 Programme](https://github.com/delphside/programme/blob/main/docs/1.0-programme.md)
  — how the work is organised: who decides, the workstreams, how a change is
  made and where things are recorded
- [2.1 Applications](https://github.com/delphside/programme/blob/main/records/2.1-applications.md)
  — each application and where its records are, including this one's
