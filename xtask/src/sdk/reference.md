Every function of the TypeScript, Python and Rust SDKs, by group. [SDKs in detail](sdks.md) has what is written by hand: sessions,
events, tools, hooks and connections.

The names are the same in all three. They are written here as in Python:

| Here | TypeScript | Python | Rust |
| --- | --- | --- | --- |
| `client.shared_tasks.add` | `client.sharedTasks.add({ title, workspace })` | `client.shared_tasks.add(title=…, workspace=…)` | `client.shared_tasks().add(SharedTaskAddParams { … })` |
| `session.files.read` | `session.files.read({ path })` | `session.files.read(path=…)` | `session.files().read(args::FilesRead { … })` |
| Only one thing is needed | `client.schedules.pause("nightly")` | `client.schedules.pause("nightly")` | `client.schedules().pause("nightly")` |

What needs a session is there twice: `client.tasks.cancel` takes the `session_id`, and `session.tasks.cancel` knows it. Names of
parameters and results are those of the protocol, in snake case, in all three. Each type has the same comments in the SDK and in
[the schema](../schema/stewpot.schema.json).

A call fails with an error that has a `code`, such as `forbidden` when the token lacks the scope, and says whether to try again.
