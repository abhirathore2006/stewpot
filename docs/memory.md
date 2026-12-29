# Memory

Agents can remember things between sessions, such as how you deploy. You can see, add and delete what they remember.

## See, add and delete

```sh
stewpot memory list                                      # about you, and about this folder
stewpot memory list deploy                               # only what has this word
stewpot memory add "Deploys go out on Tuesdays"          # about this folder
stewpot memory add --user "I like short answers"         # about you, in every folder
stewpot memory add --days 14 "The old API is still up"   # forgotten after 14 days
stewpot memory undo project/mem_…                        # takes the last change or deletion back
```

`list` shows the ID, the date and the text of each entry:

```text
project/mem_01a2c35afe3475fbbf92585e49c84214  2026-12-29, until 2027-01-12
    The old API is still up
```

> **Warning: loss of data.** `stewpot memory forget ID` deletes an entry for good, with its older version. It asks first. Where nobody can answer, such as in a script, it changes nothing unless you add `--yes`. The logs of sessions that used the entry still
> hold its text.

The same is in the web app under **Memory**.

## What is remembered where

| What | How long | Who sees it |
| --- | --- | --- |
| `user` memory | Until it is deleted | All your agents |
| `project` memory | Until it is deleted | All agents in this folder |
| `agent` memory | Until it is deleted | One [named agent](agents.md), in every folder |
| `session` memory | As long as the session | This session |
| [Scratchpad](sessions.md#scratchpads) notes | As long as the scratchpad | This session |

An agent saves a memory with a tool, `core.memory_write`. Your [rules and modes](permissions.md) count for it, as for each tool that changes something. Keys and passwords that
Stewpot recognizes are taken out. An entry notes whether [untrusted content](untrusted-content.md) was in the conversation when it was written.

Agents get memory as data. It cannot change rules or modes.

## Search by meaning

Search looks for words. To find other words with the same meaning too, name a model that compares texts, from OpenAI or a provider with the same API:

```toml
[memory]
search_model = "openai/text-embedding-3-small"
```

> **Caution:** Stewpot sends what is remembered to this model, without the secrets that it recognizes. The cost is not in Stewpot's figures.

If the model does not answer within 10 seconds, only words are searched.

## Limits

- An entry can have 4096 bytes. Each kind of memory can have 500 entries.
- `--days` takes 1 to 3650.
- 8 KiB of memory at most are given to an agent at the start. It can search for the rest.
- Memory is Markdown files in the folder that `stewpot memory store` names, unless a [plugin](plugins.md) keeps it.
