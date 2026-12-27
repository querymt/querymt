# Deviations archive

## DEV-1: Split the no-return-route guard from the scoped port
- Ref: `tasks.md`, 1.4
- Planned: Add the scoped kernel port and dispatch route together with rejection on paths without return routing.
- Implemented: Added only the shared request-only rejection and the line-oriented stdio regression. Left 1.4 unticked and native support unadvertised; no scoped API or admission path was added.
- Why: The round reached its context stop marker during 1.4. The verified guard is safe on its own and leaves the existing public contracts unchanged.
- Decision: reviewer
- Status: accepted
- Decided by: reviewer

## DEV-2: Account for the scoped kernel port in the line budget
- Ref: `tasks.md`, 1.4 and 7.2; `scripts/agent-kernel-allowance.json`
- Planned: Add a kernel-owned outbound operation port and scoped entry points while preserving existing public signatures and package boundaries.
- Implemented: Listed the new port file in the kernel gate and raised the production-line allowance from 49,655 to the measured 49,812. The public API snapshot records only additive items.
- Why: The prior allowance was fully used. The port and entry points belong in the kernel; hiding them from the gate or removing unrelated code would not preserve the design.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter
  > (Accept measured increase) Raise the kernel allowance from 49,655 to 49,812 production lines. The 157-line increase covers the design-required scoped port and additive entry points, preserves existing signatures and package boundaries, and satisfies the gate’s documented deviation policy.
