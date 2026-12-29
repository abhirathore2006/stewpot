# Memory

| Layer | Lasts | Seen by |
|---|---|---|
| Conversation | until it is summarized to save room | the session |
| Scratchpad notes | as long as the session, through summaries | the session |
| `session` memory | the session | the session |
| `agent` memory | until deleted | one named agent, in every workspace |
| `project` memory | until deleted | every agent in the workspace |
| `user` memory | until deleted | all your agents |
| Past sessions | as long as their logs | searched on request, in the same workspace |

```sh
stewpot memory list                     # or: list <words>, list --agent builder
stewpot memory add "Deploys go out on Tuesdays"
stewpot memory add --days 14 "The old API is still up"   # forgotten after two weeks
stewpot memory undo project/mem_…       # take back the last change or deletion
stewpot memory forget user/mem_…        # erase it for good
```

Saving a memory passes the same approval rules as any change. Secrets are redacted, and each entry records whether
untrusted content was in the context when it was written. Memory is given to the model as data and cannot change
permissions. What says the same as an entry that is there does not become a second one. Erasing a memory does not remove it from the
session logs.

Search matches words. To find what means the same in other words too, name a model for it, from OpenAI or any provider that
speaks its protocol, such as one on your own computer:

```toml
[memory]
search_model = "openai/text-embedding-3-small"
```

What is remembered is then sent to that model when somebody searches, secrets left out, and what it costs is not in Stewpot's
figures. If it does not answer, words alone are looked for, and the answer says so. A plugin that keeps memory searches its own way.
