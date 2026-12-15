# VIrage constitution

## Principles

1. **Reproducible starting conditions.** Every scenario must define a verifiable initial state, ordered actions and a measurement window. Results must identify changes that affect comparisons.
2. **Traceable measurements.** Each run must preserve context and raw timestamped samples. Document units, sources and measurement semantics.
3. **Extensible collection.** A third-party collector must be able to add a metric through a documented contract. Built-in collection must suffice for a reference run. Version incompatible contract changes.
4. **Failure diagnostics.** Supervision must survive unexpected game termination. Mark incomplete runs and exclude them from comparisons along with runs under divergent conditions.
5. **Verifiable comparisons.** An A/B comparison must identify the tested change, shared conditions and variation across repetitions. Run data must support automated reading through the documented contract.

## Scope

Operators provide game files, emulator binaries and saves locally. The repository holds tools, scenarios and documentation. Git-ignored locations hold local data and captures.

## Validation

Review changes to scenarios, collection or output formats against acceptance criteria. Any change to the measurement path requires checking collection overhead on a reference run.

## Governance

Amendments describe the reason, consequences and migration needed for consumers. The maintainer approves through review. Major versions cover governance breaks, minor versions cover additions or extensions, and patches cover editorial changes. Review applicable principles in every specification and code review.

**Version** 1.0.0 · **Ratified and last amended** 2026-11-30
