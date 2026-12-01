---
layout: home
title: BOSS — Beer Open Source Software for System Modeling
---

# BOSS

Open-source software for one coordination problem: how to use a
limited set of assets, plus a work force of people, robots and
automatons, to perform complex jobs. It is event-sourced, and it
models a company with eight primitives: resource pools, jobs, steps,
stations, executors, machines, protocols and the audit record.
Named in tribute to **Stafford Beer**, the British cybernetician
whose work on the Viable System Model and Project Cybersyn
shaped how we think about modeling organizations in software.

The full thesis, founding ideas, and core design principles live
canonical in [CLAUDE.md](https://github.com/algedonic-dev/boss/blob/main/CLAUDE.md)
— the project's coding-and-design rulebook — and the
[README](https://github.com/algedonic-dev/boss#readme) opens with the
model in plain words. This page is the
documentation directory.

## Start here

| If you want to… | Read |
| --- | --- |
| Understand what BOSS *is* | [CLAUDE.md §Project Overview + §Founding ideas](https://github.com/algedonic-dev/boss/blob/main/CLAUDE.md#project-overview) |
| Learn the eight primitives and the rules that connect them | [The factory taxonomy, v2](design/factory-taxonomy-v2.md) |
| See a worked station tree | [The Algedonic station tree](design/station-tree.md) |
| Extend BOSS with your own protocols and steps | [Extending BOSS](design/extending-boss.md) |
| Read the correctness thesis | [The BOSS correctness protocol](design/correctness-protocol.md) |
| See the architecture | [Architecture diagrams](architecture-diagram.md) |
| Read the decision record | [Baseline Architecture Decisions](architecture-decisions.md) |
| Run BOSS locally | The repo's [Quick start](https://github.com/algedonic-dev/boss#quick-start) |

## Subdirectory map

- **[design/](design/)** — living design references (correctness,
  testing, the taxonomy and the station tree, the reading frames,
  extending, plus the registry patterns). A design under discussion
  is a packet in BOSS, not a file here; settled decisions fold into
  [`architecture-decisions.md`](architecture-decisions.md).
- **[runbooks/](runbooks/)** — operator + developer runbooks.
- **[architecture/](architecture/)** — the Mermaid sources of the
  four architecture diagrams, and nothing rendered: the app's
  Knowledge Base page (`/engineering/kb`) draws each one in the
  browser from its `.mmd` file.
- **[formal/](formal/)** — TLA+ specs (`StepStatus.tla` for the
  Step lifecycle, `LedgerPeriodLock.tla` for journal posting +
  period locks) that the TLC model checker exhaustively verifies on
  a bounded model. (Kani proofs are not here; they live in the
  `boss-ledger` crate.)
