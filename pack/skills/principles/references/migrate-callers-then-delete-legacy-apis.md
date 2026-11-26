# Migrate callers, then delete legacy APIs

Apply this when you add a new internal API and old callers still exist.

Move every caller to the new API. Delete the old API in the same change. Do not keep a compatibility layer.

- Do not keep the old path and the new path side by side.
- Add no shim, no adapter and no deprecated alias.
- Update the tests so that they assert the new contract.
- Delete the tests that only protect implementation details from before the change.

This applies when all of these are true:

- No external user depends on backward compatibility.
- The project can take a coordinated breaking change.
- The new API is part of a simplification or a refactor.

If one of these is false, tell the user before you choose a migration plan.
