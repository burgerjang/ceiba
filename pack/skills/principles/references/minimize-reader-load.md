# Minimize reader load

Apply this when you review or shape code that is hard to trace.

Reader load is the work that a reader does to understand code. It has two separate parts. Keep both small.

- Layers: the number of steps between the question and the answer.
- State: the hidden or mutable values that the reader must hold in mind.

To cut layers, inline layers that only forward a call: a wrapper with one caller, an adapter with no second implementation, a pass-through method.

To cut state, shrink its scope. Prefer a return value to a mutation, a local to a field, a field to module state, and module state to a global. Derive a value instead of keeping two copies in sync.

State an invariant once, at the boundary. Do not repeat it in every consumer.

The test: can a new reader answer "where does X come from?" and "what can change X?" in under 30 seconds? If not, cut layers or cut state.
