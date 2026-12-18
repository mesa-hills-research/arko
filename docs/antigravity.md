# Antigravity

Install Antigravity CLI 1.5.14 or later and run `agy` to sign in to your Google AI plan. Then
start Arko with an `agy:` model.

```sh
arko -m agy:neon
arko -m agy:neon --worker-model agy:flash
```

Use `/model` to see the models and effort levels available on your account. The short names are
`agy:neon`, `agy:argon`, `agy:hydrogen`, `agy:helium`, `agy:flash`, `agy:opus`, `agy:sonnet`,
and `agy:gpt-oss`. You can also use full names like `agy:gemini-helium`. Worker profiles accept
the same names.

The CLI runs the model. Arko supplies the instructions, tools, and approvals. Antigravity's project
customizations do not run, so put project instructions in `AGENTS.md` for Arko to read.

If you run out of quota, the agent stops at the error and resumes when the quota resets. If
neither `agy` nor the plan's usage report gives a reset time, the agent waits for your next
message.

`/cost` shows how much of each plan window you've used. It also estimates what the session's
calls would cost at API prices. Your plan covers those calls.
