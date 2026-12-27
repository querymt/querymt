# Deviations archive

## DEV-1: Split the no-return-route guard from the scoped port
- Ref: `tasks.md`, 1.4
- Planned: Add the scoped kernel port and dispatch route together with rejection on paths without return routing.
- Implemented: Added only the shared request-only rejection and the line-oriented stdio regression. Left 1.4 unticked and native support unadvertised; no scoped API or admission path was added.
- Why: The round reached its context stop marker during 1.4. The verified guard is safe on its own and leaves the existing public contracts unchanged.
- Decision: reviewer
- Status: accepted
- Decided by: reviewer
