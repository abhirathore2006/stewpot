# Dictation

Speak instead of typing. What you say becomes text in the message box, where you can correct it. It is never sent by itself.

```
╭─────────────────────────────────────────────────────── manual ─╮
│ ❯ Look at the cart:                                            │
╰────────────────────────────────────────────────────────────────╯
  ● Listening 0:12  to whisper-cli  ctrl+t: done  esc: throw away
```

A program on your computer does it, or a server. You choose which in your settings. Stewpot has nothing of the kind built in, and
installs and downloads nothing.

## Choose who does it

In your `~/.stewpot/config.toml`, on the computer that runs Stewpot, one of these. `stewpot dictation` shows what counts now and what
is missing.

**A program on this computer,** such as [whisper.cpp](https://github.com/ggml-org/whisper.cpp). It reads the recording and prints the
text. The sound stays on the computer:

```toml
[dictation]
command = "whisper-cli"
args = ["-m", "~/models/ggml-base.bin", "-l", "{language}", "-nt", "-np", "-f", "{file}"]
```

**A server** with the address `/audio/transcriptions` of the OpenAI API. Many have it, also ones for your own network. The sound goes
there:

```toml
[dictation]
base_url = "https://api.openai.com/v1"
model = "whisper-1"
```

**A plugin** that brings [a part for speech](hooks-and-plugins.md#a-program-that-goes-on-running). The sound goes to its program:

```toml
[dictation]
plugin = "acme.scribe"
```

```sh
stewpot login dictation         # store its key, if it needs one
stewpot dictation test note.wav # turn a file into text, to see whether it works
```

| Key | |
| --- | --- |
| `command`, `args` | The program, by name or whole path. `{file}` stands for the recording and has to be there; `{language}` for the language, or `auto` |
| `env` | Variables of its environment. It gets none of yours but a few, such as `PATH` |
| `sandbox` | `{ read = ["~/models"] }`: what it may read besides the files that its arguments name |
| `base_url`, `model` | The server, and the model to ask it for |
| `api_key_env` | The environment variable that holds the key. Without it the stored key counts, and at the address of OpenAI the one for models |
| `language` | The language you speak, such as `en` or `de`. Without it the program or server finds out |
| `timeout` | Seconds to wait for the text: 120 when you say nothing, at most 600 |

A project cannot set any of this. The administrator can set it for everybody, and
[`locked = ["dictation"]`](settings.md#the-administrators-file) without a value forbids it. The browser's own speech service is
then not offered either.

When what you chose cannot run now, because the program is missing, its key is, or a sandbox is required and there is none, the
terminal, the page and `stewpot dictation` say so before you speak. Nothing else is used in its place.

## In the terminal

`ctrl+t` or `/dictate` starts, and `ctrl+t` or enter ends it. The text goes where the cursor is. `esc` throws the recording away. It ends by
itself after five minutes. These keys and that limit also work while Stewpot waits for another computer. When a recording ended by itself, the next
`ctrl+t` or enter only confirms that, unless you pressed another key before: it approves nothing and sends no words that you did not read. While it listens a line says so, with the time and where the sound goes, also below a request that
waits for your answer.

Recording needs a program too: `rec` or `sox` (SoX), or `ffmpeg`, and on Linux also `arecord` or `pw-record`. Stewpot takes the first it finds
on your `PATH`, never one in the project. On Windows only SoX is looked for. To use another program or microphone:

```toml
[dictation.recorder]
command = "ffmpeg"
args = ["-nostdin", "-loglevel", "error", "-f", "avfoundation", "-i", ":1", "-ac", "1", "-ar", "16000", "-y", "{file}"]
```

With `{file}` it writes WAV into a private file, which is deleted right after. Without it, it writes WAV to its output, and nothing is on
the disk. It has to end when it is interrupted, as with ctrl+c. After two seconds it is ended, with all that it started.

**The microphone goes off however Stewpot ends** on macOS and Linux, also when its window is closed or it is killed. A second small process of
`stewpot`, `recorder-guard`, sees to that and deletes the file. When only that one is killed, Stewpot ends the recorder itself and says so.
Two things escape them: a recorder that puts itself into a process group of its
own, and on a Mac, somebody who kills both processes at once, as `killall -9 stewpot` does. On Windows a recorder can go on when
Stewpot is killed.

On a Mac, the system asks whether your terminal may use the microphone.
When it may not, the recording is silent, and Stewpot says so.

With `stewpot --remote`, the terminal records on the computer you sit at, and the settings of the service say who turns it into text.

## In the browser and the desktop app

The microphone button uses your program or server when you have set one up. The page records, and the service of your Stewpot does
the rest. Press the button again when you are done. When a recording ended by itself, the next press on it or on Send only confirms that. **Throw away** or Escape drops it. Leaving the session throws it away as well. When the page is hidden it
stops listening and writes down what it has.

The page asks once before it sends sound to your Stewpot, with the name of the computer that it runs on. It asks at a `localhost` address
too, and in the desktop app: through a tunnel, such as [one with ssh](deploy.md), that can be another computer, and the page cannot tell.

Without a setting, the button uses the speech recognition of the browser, [as before](web.md#the-message-box). When there is none
either, it says why, and what to set.

## Where the sound goes

- **You are asked first** when it leaves the computer you sit at, with the name of the place. The yes is for that place only: another
  one asks again. In the browser, **Settings** takes it back; in the terminal, `stewpot dictation forget`. In the terminal, a program or a server at a `localhost` address needs no question when Stewpot runs on the same computer. The browser always asks.
- If the settings change between your yes and the recording, it is refused and goes nowhere.
- The program runs in the [sandbox](threat-model.md), without network. It can read the recording, the files its arguments name and what `read` names, and
  cannot write to your project. Where there is no sandbox, as on Windows, it runs without one, unless one is required.
- A server is reached under the [rules of the network](network.md), over `https`, or `http` in your own network. A redirect is not followed. Its key goes to no other address.
- **Nothing is kept on purpose.** A recording that has to be in a file is in a private folder in Stewpot's data folder, and goes when it became text.
  When Stewpot is killed or the power fails, it can stay there until Stewpot starts the next time. Neither the sound nor the text is in a log, in telemetry or in an event. The text is in the session once you send it, like
  everything you type.
- The text is one line of plain characters. At the start of the box a `/` or `!` is taken off, so that no word is a command.
- [Masking](masking.md) does not see the sound. It sees the text when you send it to a model.

## Limits

- A recording has at most 10 MB and five minutes. WAV, FLAC, Ogg with Opus or Vorbis, and MP3 are taken; the content decides, not the name. Two are turned
  into text at a time.
- **Nobody counts what a server costs.** It is in no [usage](usage.md) and no budget: those count tokens of models, and these servers charge by the minute.
- `[approved]` is about models that work for agents and does not cover this. An administrator limits it with `locked` or `[network] only`.
- The recorder in the terminal does not run in the sandbox, since it needs the microphone. It is started directly, without a shell, and gets none of
  your keys.
- This was tried with stand-ins for the recorder, the program and the server, and in Chromium with sound made in the page. It was not tried with a real
  microphone, whisper.cpp or a real service.

Clients have the methods `dictation/get` and `dictation/transcribe`, see the [SDK reference](sdk-reference.md#dictation).
