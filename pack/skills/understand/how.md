# How

Use this file to answer "how does X work?", to walk through code before a change, and to answer where code belongs ("which module owns this?", "is this the right layer?"). For "why is it this way?", use `skills/understand/why.md`.

1. Set the scope. If the scope is ambiguous, state your interpretation and explore. The user can redirect you.
2. Find the entry points. If the session has a code index or a code search tool, use it first. An empty result from an index is not proof that the code does not exist. Confirm it with a plain text search.
3. Explore and explain in one pass.
   - If the session can start a read-only subagent, give it the question and the brief below. The bulk of the reading then stays out of your context.
   - If not, do the same work yourself.
4. Present the explanation. If a subagent wrote it, edit lightly for clarity or for context from the conversation. Do not rewrite it.

## Brief

> You are writing an architectural explanation for a senior engineer. Explore the codebase and write an explanation that a senior engineer unfamiliar with this area could read and walk away with a solid mental model. They should understand the architecture well enough to start working in it confidently. You have read-only access to the codebase.
