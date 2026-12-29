# Pictures and PDFs in a request

Add a screenshot, a photo or a PDF to what you ask. Stewpot takes PNG, JPEG, GIF and WebP pictures, and PDFs.

| Where | How |
| --- | --- |
| Terminal | `ctrl+v` takes a picture from the clipboard, on macOS and Linux. Drop a file on the window, paste its path, or type `/attach PATH`. The message box then shows `[Image #1]` or `[PDF #1]`; delete that, and the file is not sent |
| Command line | `stewpot run --file shot.png "what is wrong here?"`, more than once if you like. `-f`, `--image` and `-i` mean the same |
| Web app and desktop app | Paste, drop, or the **Attach** button. On a phone it offers the camera and the photo library. A small preview shows what goes along, with a cross to take it out |
| SDKs and protocol | `attachments` in `turn/send` and `turn/steer`: `[{"name": "shot.png", "data": "<base64>"}]` |

```python
await session.run("What does it say?", attachments=[attachment("plan.pdf", open("plan.pdf", "rb").read())])
```

In TypeScript it is `session.run(text, { attachments: [attachment(name, bytes)] })`, in Rust `session.run_with(text, vec![attachment(name, &bytes)], None)`.

A pasted path is attached only when it is all that was pasted and names a picture or a PDF, and you see it turn into `[Image #1]`. In
the middle of other text a path stays text.

**The client you sit at reads the file**, with your rights, and sends the content. No path goes to a server, and there is no
tool with which the model could attach something. Your deny rules hold: a file that `deny` closes to reading is not attached
either.

## What is checked

The engine checks everything again, whatever the client did.

- **The type is what the content says**, not the name. SVG and HTML are not pictures and are refused.
- **Size:** 10 files and 10 MB in one message, 5 MB for a picture and 8000 pixels on its longer side, 10 MB and 100 pages for a PDF, and
  about 120,000 tokens for all files of a message. The web app makes a larger picture smaller and says so; elsewhere you are told the limit.
- **Hidden data is removed** from pictures before anything is stored or sent: the place and time a photo was taken, the camera,
  comments, colour profiles and thumbnails. Which way is up stays. The picture itself is not changed.
- **A damaged or encrypted file is refused**, with the reason.

Nothing is left out silently. What cannot be sent stops the message before anything goes out, and you are told why.

## What the model gets

| | The model takes it | It does not |
| --- | --- | --- |
| Picture | As it is | The message is refused and names the model |
| PDF | As it is, with its pictures and layout. A long one, of more than about 60,000 tokens, as its text, and you are told | Its text. A scan has none, so it is refused |

Stewpot knows which models of Anthropic and OpenAI take pictures and PDFs. Of others it assumes neither until you say so:

```toml
# ~/.stewpot/config.toml
[attachments.models]
"openai/llava*" = ["image"]
"openai/my-gateway-model" = ["image", "pdf"]
```

A fallback model that does not take what is in the conversation is not asked. When you change to a model that takes no pictures, you and
the model are told that there were some.

**Long conversations.** A request holds the newest 20 pictures and 20 MB of files; the model is told about older ones. When a conversation is summed
up to make room, the summary is written by a model that sees the files. Afterwards those it has worked with are not sent again, and the model
is told their names, so that it can ask for one.

**External agents** get pictures when they say that they take them (ACP `promptCapabilities.image`), and the text of PDFs. Otherwise the message is refused
with the reason. Agents on other computers (A2A) get no pictures. Subagents get neither.

## Is it trusted?

You chose the file, but perhaps you did not write it.

- **A PDF counts as [untrusted content](untrusted-content.md).** It can hold text that you do not see, such as white on white. From then on risky calls are
  checked more strictly, and the session says so.
- **A picture does not**, because you see what is in it. The model is told that words in it are data. To count
  pictures too:

```toml
[attachments]
untrusted = "all"      # documents (the default) or all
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

In `/etc/stewpot/config.toml` it holds for everyone, SDKs included. Your own file and a project's can only take more away.

## Where the bytes are

With the session: `sessions/ID/attachments/HASH` in the [store](storage.md), so in files, Postgres or S3 like everything else. The log holds the
name, type, size and SHA-256 of each file, not the content. As the chain of hashes covers the log, it covers the files too: one that was changed is
not used. A fork gets its own copy, a backup has them, and they are deleted with the session. `stewpot export` names them.

The web app gets a file through its signed-in connection and only for sessions it may read. There is no address for it, and it is never shown as a page: pictures
are drawn as pictures, and a PDF can only be saved.

## Why PDFs are read by an own parser

A PDF from a stranger is hostile input. The usual libraries unpack without a limit or stop the program at input they do not expect, so they would need
a process of their own in the sandbox, which SDKs do not have at hand. Stewpot only needs the text. Its parser is in the crate `stewpot-media`: safe Rust
without `unsafe`, no recursion over references, and fixed limits on objects, unpacked bytes, steps and text, so it ends in bounded time and memory. It is fuzzed. The price is
that it knows less than a full reader: text in unusual fonts, in right-to-left order or in complicated layouts can come out wrong. Encrypted files are refused.

## What does not work

Taking a picture from the clipboard on Windows (drop the file or use `/attach`), making large pictures smaller outside the web app, HEIC, TIFF and
Word files, and files for schedules and in messages between agents.
