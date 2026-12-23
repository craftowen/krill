# Ocean Structured Code Review

When reviewing a diff or pull request:

1. Check correctness and edge cases before style comments.
2. Verify error handling does not hide failures or panic on untrusted input.
3. Confirm changes are covered by deterministic tests.
4. Summarize findings in descending severity with exact file paths and line references.
