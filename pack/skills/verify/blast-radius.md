# Blast radius

Use this file to find what a change breaks somewhere else, before the change ships. Use it for "what could this break?" and for a small diff that you do not trust yet.

Listing the callers is not the job. A search finds the callers in a second. The job is the breakage that a search does not show.

## Do not trust your own write-up

A write-up that sounds right reads the same whether it is true or not. Do not hand back only the write-up. Find the one or two facts that the safety of the change depends on. Prove them by running code.

For each such fact, go as far down this list as is cheap. Say where you stopped.

1. You said so. This is worth nothing on its own.
2. You pointed at the line: a real `path:line`, or the source of the library.
3. You showed that the bad case cannot happen. You walked the failure step by step and it does not reach.
4. You ran it. A script or a test calls the real code and fails loudly if you are wrong.
5. You reproduced it in the running app.

Level 4 is usually one small script. The script imports the library that the app ships and calls the exact function you worry about.

## Steps

1. Read the change: the diff, the symbols it adds, changes and deletes, and what the code now does differently. Include the part that the diff does not spell out. Read the pull request and its commits if they exist.
2. Find the one fact that makes the change safe. Most changes that look risky are safe because of one fact, such as "this call drops only cache entries that are already dead". If that fact holds, most risky cases clear at once. Spend your time here, not on a long list of maybes.
3. Look where a search stops.
   - Read the source of the library that the code calls. Check its pinned version and any local patch.
   - Work out when things run: startup, shutdown, retries, callbacks and concurrent callers.
   - Follow what a symbol search misses: the JSON that an API returns, a database column, a wire format, a config key, a feature flag, another language that reads the same bytes, code three calls downstream.
4. Be honest about each risk. Give each risk a real chance and a real cost. Keep the risks that you confirmed. List separately the risks that you checked and cleared. Cite a real `path:line`. A search that finds nothing is still an answer. Never invent a caller or an API.
5. Prove the one fact. Write a script or a test that runs the real code. Put a script outside the session folder, such as in `/tmp`, unless the user wants it kept. Run it. Paste the output.

## Report

- **What the change does.** Include the part that is not obvious.
- **The one fact that makes the change safe.** State the fact, the level you reached and the proof. If you could not prove the fact, write "unproven".
- **Risks.** For each risk: how it breaks, the `path:line`, how likely, how bad, and how to check. Paste the proof for the risks that matter.
- **Cleared.** What you checked and why it is fine.
- **Before merge.** The cheapest test or reproduction that catches the real bug, with the script you wrote.

Remove private data from the report before the report goes anywhere public.
