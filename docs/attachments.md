# Pictures and PDFs

You can add a screenshot, a photo or a PDF to what you ask an agent.

**Applies to:** the terminal, `stewpot run`, the web app, the desktop app and the SDKs. PNG, JPEG, GIF and WebP pictures, and PDFs.

## Attach a file

| Where | How |
| --- | --- |
| Terminal | `ctrl+v` takes a picture from the clipboard, on macOS and Linux. Or drop a file on the window, paste its path, or type `/attach PATH`. The message box then shows `[Image #1]` or `[PDF #1]`; delete that, and the file is not sent |
| Command line | `stewpot run --file shot.png "what is wrong here?"`. Repeat `--file` for more |
| Web app and desktop app | Paste, drop, or the **Attach** button. A small preview shows what goes along, with a cross to take it out |
| SDKs and protocol | `attachments` in `turn/send` and `turn/steer`: `[{"name": "shot.png", "data": "<base64>"}]` |

```python
await session.run("What does it say?", attachments=[attachment("plan.pdf", open("plan.pdf", "rb").read())])
```

In TypeScript it is `session.run(text, { attachments: [attachment(name, bytes)] })`, in Rust `session.run_with(text, vec![attachment(name, &bytes)], None)`.

A pasted path is attached only when it is all that was pasted and names a picture or a PDF. The program that you sit at reads the file, with your rights, and sends the content. A file that a deny rule closes to reading is not attached. The model cannot attach anything.

> **Warning: exposure of secrets.** [Masking](masking.md) cannot look into pictures. A key in a screenshot goes to the model.

## Limits of a file

| What | At most |
| --- | --- |
| Files in one message | 10, with 10 MiB together and about 120,000 tokens |
| A picture | 5 MiB, 8000 pixels on its longer side |
| A PDF | 10 MiB, 100 pages |
| One request to a model | The newest 20 pictures, and 20 MiB of files. The model is told about older ones |

- **The content decides the type**, not the name. SVG and HTML are refused, and so are damaged and encrypted files.
- **Hidden data is removed** from pictures before they are stored or sent: place and time, the camera, comments, colour profiles and thumbnails.
- The web app makes a larger picture smaller and says so. Elsewhere you are told the limit.
- What cannot be sent stops the message before anything goes out, and you are told why.

## What the model gets

| File | The model takes it | It does not |
| --- | --- | --- |
| Picture | As it is | The message is refused and names the model |
| PDF | As it is, with its pictures and layout. A long one, of more than about 60,000 tokens, as its text, and you are told | Its text. A scan has none, so it is refused |

Stewpot knows which models of Anthropic and OpenAI take pictures and PDFs. Say so for others in your `config.toml`. The longest pattern counts:

```toml
[attachments.models]
"openai/llava*" = ["image"]
"openai/my-gateway-model" = ["image", "pdf"]
```

- When you change to a model that takes no pictures, you and the model are told that there were some.
- [External agents](external-agents.md) get pictures when they say that they take them, and the text of PDFs. Agents on other computers get no pictures. Subagents get neither.

## Untrusted content

**A PDF counts as [untrusted content](untrusted-content.md)**, because it can hold text that you do not see. From then on risky calls are checked more strictly. A picture does not. To count pictures too:

```toml
[attachments]
untrusted = "all"      # "documents" unless you set it
```

## Masking, guardrails, budgets

- **[Masking](masking.md) cannot look into pictures.** A key in a screenshot goes to the model. The session says so at the first picture when masking hides or refuses
  something. It does look at the text of PDFs: with something in it that has to be hidden, only the masked text is kept and sent, and with something that a
  rule refuses, nothing is. What of a PDF masking did not see, you are told: pages without text, pictures, text that cannot be read, and a file that
  can show other programs another text than Stewpot reads.
- **[Guardrails](guardrails.md)** on requests see the name, type and size of each file after your words, and the text of a PDF. A guardrail
  that would hide a part of that refuses the message, as nothing can be cut out of a file.
- **Token estimates** count a picture by its size, and a PDF by its pages and text. Budgets count what the provider reports.

## Forbid them

```toml
[attachments]
allow = []             # or ["image"], or ["pdf"]
```

In the [administrator's file](administrator.md) it holds for everybody, SDKs included. Your own file and a project's can only take more away.

## Where the bytes are

With the session: `sessions/ID/attachments/HASH` in the [store](storage.md). The log holds the name, type, size and SHA-256 of each file, and a file that was changed is not used. A fork gets its own copy, a backup has them, and they are deleted with the session.

## What does not work

- A picture from the clipboard on Windows. Drop the file, or use `/attach`.
- HEIC, TIFF and Word files.
- Files for schedules, and in messages between agents.
- Some text of PDFs: text in unusual fonts, in right-to-left order or in complicated layouts can come out wrong.

## If something goes wrong

| Message | Cause | Do this |
| --- | --- | --- |
| `… takes no pictures, and shot.png is one` | The model does not take pictures, or Stewpot does not know that it does | Choose another model, or name it below `[attachments.models]` |
| `… is neither a PNG, JPEG, GIF or WebP picture nor a PDF` | Another type | Convert the file |
| `pictures cannot be attached here; [attachments] allow in the config says so` | You, the project or the administrator forbids them | See [Forbid them](#forbid-them) |
