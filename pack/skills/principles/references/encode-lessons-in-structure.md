# Encode lessons in structure

Apply this when you write the same instruction a second time, or when the user corrects the same mistake again.

Encode the rule as a lint, a metadata flag, a runtime check or a script. Do not add more text.

- Text fails silently when an agent skips it. A check fails loudly.
- If the lesson needs judgment and no check can encode it, make the instruction more prominent. Add an example of the failure.
- If the fix is structural, use only the structural fix. The instruction is a symptom.

To find and fix a class of repeated mistakes, follow `skills/improve/correct.md`.
