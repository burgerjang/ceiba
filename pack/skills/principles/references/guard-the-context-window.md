# Guard the context window

Apply this when the context fills up: large outputs, long files, repeated reads or planning for parallel work.

An overfull context lowers the quality of reasoning, loses detail in compression and stops progress.

- Size each phase and cap its scope. Limit the files for each phase. Count what each mechanism costs.
- Read the part of a file that you need, not the whole file.
- Do not read the same file again when nothing changed it.
- Filter a large command output before it reaches the context: count, search or take the tail.
- If the session can start subagents, give bulk reading to a subagent. Keep its summary in the main thread, not the raw output.
- Write long results to a file. Keep the path and a short summary in the context.
