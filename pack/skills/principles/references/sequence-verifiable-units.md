# Sequence verifiable units

Apply this to work with several steps, such as a sweep, a migration or a run of similar edits, and to the order of commits and pull requests.

Split the work into small units. Each unit ends in a state that a check can prove. Do not start the next unit until the current unit passes.

- Treat each unit as a bracket: a known good state, one change, the check, then the next unit.
- Run the check of each unit even when a tool made the edits.
- Deliver in the order that proves the work. Put the failing test before the fix, the subtraction before the new shape, and the baseline before the change.
- Make each commit stand on its own.
