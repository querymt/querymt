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

## DEV-3: Driver accounting verified before transport budgets
- Ref: `tasks.md`, 2.3; `design.md`, section 5
- Planned: Bound registration history, active work, bytes and queues through release, with control capacity reserved.
- Implemented: Verified per-connection operation slots, native JSON payload limits, and retained capacity through delayed cancellation settlement and unread outcomes. Raw frame, decoded media, registration, and general transport queue budgets and control reserve are not implemented. Task 2.3 remains unticked and native advertisement remains off.
- Why: The pinned SDK byte-stream adapter parses unbounded lines and its actors use unbounded queues before the operation driver sees a frame. A driver payload check cannot substitute for bounding those transport resources.
- Decision: reviewer
- Status: accepted
- Decided by: reviewer

## DEV-4: Worker cancellation precedes physical writer integration
- Ref: `tasks.md`, 2.4; `design.md`, section 5
- Planned: Suppress unsent work and reap worker and transport state under deadlines.
- Implemented: The driver resolves cancellation, deadlines and EOF locally, tracks workers through settlement, and revokes admission if the link does not settle. The SDK publishes into a queue and arms cancellation at publication; the fixture proves cancellation before publication, not between enqueue and the first byte. Production transport shutdown wiring and deadline-specific fixtures remain open. Task 2.4 remains unticked.
- Why: The SDK prepared-request handle does not let the driver withdraw an already queued frame or close the physical edge. That needs a writer boundary and connection-owned teardown before advertisement.
- Decision: reviewer
- Status: accepted
- Decided by: reviewer

## DEV-5: Physical stdio limits before full connection admission
- Ref: `tasks.md`, 2.3; `design.md`, section 5
- Planned: Bound registration history, decoded media, and every connection queue through release, with reserved control capacity.
- Implemented: Bounded raw lines, the input handoff and serialized output lanes on the SDK stdio duplex path. Reserved control slots and verified they can make progress ahead of queued native frames. Task 2.3 remains unticked and native advertisement stays off.
- Why: The SDK exposes its transport channel but not bounded admission to its internal outgoing, task or parked-message queues. Those producers and handlers need admission limits before stock activation. Registration admission and decoded media have no wired call sites yet.
- Decision: reviewer
- Status: accepted
- Decided by: reviewer

## DEV-6: Verify mixed setup validation before making native catalogs available
- Ref: `tasks.md`, 3.1
- Planned: Validate and materialize native declarations in new, cold load and cold resume in one task, with both setup scenarios verified.
- Implemented: Verified request-shape rejection on the scoped runtime for mixed duplicate names, empty native IDs and duplicate native IDs. These requests neither create a session nor call the port. Well-formed native setup still fails closed, and 3.1 remains unticked. Connection history, workspace and tool policy still need to be checked in the setup flow before catalog effects.
- Why: This round established the transport budgets and verified the atomic shape check; native materialization and the ready-server scenario need the next round.
- Decision: reviewer
- Status: accepted
- Decided by: reviewer

## DEV-7: Account for mixed-list validation in the kernel allowance
- Ref: `tasks.md`, 3.1; `scripts/agent-kernel-allowance.json`
- Planned: Validate native setup under the kernel's existing mixed-list validation without changing public contracts or package boundaries.
- Implemented: Raised the production-line allowance from 49,812 to the measured 49,832. The public-item list and test-support allowance are unchanged.
- Why: The original allowance was fully used. The extra lines validate request shape at the existing scoped entry point and share the duplicate-name check with the peer path.
- Decision: arbiter
- Status: accepted
- Decided by: arbiter. "(accept increase) Accept the measured kernel allowance increase from 49,812 to 49,832 production lines. The 20 lines implement scoped native validation and shared duplicate-name checks without expanding public contracts or dependency boundaries."
