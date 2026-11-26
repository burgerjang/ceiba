# Test behavior, not implementation

Apply this when you write, change or keep a test.

A test is a claim about what users of the code can observe through its interface: return values, errors, state that they can read back, and effects on outside systems. Private helpers, internal call order and intermediate data are implementation.

Judge each test against two imagined edits.

1. Break the behavior: a wrong value, or an effect that is skipped or doubled. If the test still passes, it proves nothing. Common causes are a loose assertion, an expected value computed by the code under test, and an assertion on data that the test built itself.
2. Change the internals and keep every observable result. If the test fails, the test is pinned to the implementation.

Keep a test that catches the first edit and survives the second. Rewrite or delete the other tests.

- Drive the code through its public interface with a concrete input.
- Derive the expected value from the requirement, not from the code.
- Treat what an external service receives as behavior. A call to an internal helper is not behavior.
- Pair each "this never happens" test with a case where it does happen.
- Assert the error type that callers branch on, not the error message.
