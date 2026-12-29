# Dictation

Dictation lets you speak, and puts what you said as text into the message box, where you can correct it.

**Applies to:** the terminal, the web app and the desktop app. A program on your computer or a server turns speech into text. Stewpot has none built in, and downloads none.

Text is never sent by itself.

> **Note:** This was tried with stand-ins for the recorder, the program and the server. It was not tried with a real microphone, whisper.cpp or a real service.

## Choose who does it

Do this on the computer that runs Stewpot.

1. Write one of these into your `config.toml`.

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

   **A plugin** that brings [a part for speech](write-plugins.md#a-program-that-goes-on-running). The sound goes to its program:

   ```toml
   [dictation]
   plugin = "acme.scribe"
   ```

2. If the server needs a key, store it.

   ```sh
   stewpot login dictation
   ```

3. See what counts now, and what is missing.

   ```sh
   stewpot dictation
   ```

   ```text
   Speech becomes text with whisper-cli, on this computer.
   The terminal records with /opt/homebrew/bin/ffmpeg.
   ```

4. Turn a recording into text, to see that it works.

   ```sh
   stewpot dictation test note.wav
   ```

| Key | Meaning |
| --- | --- |
| `command`, `args` | The program, by name or whole path. `{file}` stands for the recording and has to be there; `{language}` for the language, or `auto` |
| `env` | Variables of its environment. It gets none of yours but a few, such as `PATH` |
| `sandbox` | `{ read = ["~/models"] }`: what it may read besides the files that its arguments name |
| `base_url`, `model` | The server, and the model to ask it for |
| `api_key_env` | The environment variable that holds the key. Without it the stored key counts, and at the address of OpenAI the one for models |
| `language` | The language you speak, such as `en` or `de`. Without it the program or server finds out |
| `timeout` | Seconds to wait for the text: 120 unless you set it, at most 600 |

A project cannot set any of this. The administrator can set it for everybody. [`locked = ["dictation"]`](administrator.md) without a value forbids it, the browser's own speech service too.

## In the terminal

1. Press `ctrl+t`, or type `/dictate`. If the sound leaves this computer, Stewpot asks you first.
2. Speak. A line shows the time and where the sound goes.

   ```text
   ● Listening 0:12  to whisper-cli  ctrl+t: done  esc: throw away
   ```

3. Press `ctrl+t` or enter to end. The text goes where the cursor is. `esc` throws the recording away.

A recording ends by itself after five minutes. The next `ctrl+t` or enter then only confirms that.

The terminal needs a program that records: `rec` or `sox` (SoX), or `ffmpeg`, and on Linux also `arecord` or `pw-record`. Stewpot takes the first that it finds on your `PATH`, never one in the project. On Windows only SoX is looked for. To use another program or microphone:

```toml
[dictation.recorder]
command = "ffmpeg"
args = ["-nostdin", "-loglevel", "error", "-f", "avfoundation", "-i", ":1", "-ac", "1", "-ar", "16000", "-y", "{file}"]
```

With `{file}` it writes WAV into a private file, which is deleted right after. Without it, it writes WAV to its output. It has to end when it is interrupted, as with ctrl+c; after two seconds it is ended.

On a Mac, the system asks whether your terminal may use the microphone. When it may not, the recording is silent, and Stewpot says so.

With `stewpot --remote`, the terminal records on the computer that you sit at, and the settings of the service say who turns it into text.

## In the browser and the desktop app

Press the microphone button, speak, and press it again. **Throw away** or Escape drops the recording, as does leaving the session. When the page is hidden, it stops listening and writes down what it has.

The page asks once before it sends sound to your Stewpot, with the name of the computer that it runs on. It asks at a `localhost` address too: through a tunnel, that can be another computer.

Without a setting, the button uses the [speech recognition of the browser](web.md#the-message-box), if there is one.

## Where the sound goes

- **You are asked first** when it leaves the computer that you sit at. The yes is for that place only. **Settings** in the browser takes it back, and `stewpot dictation forget` in the terminal.
- **A program** runs in the [sandbox](sandbox.md), without network. It can read the recording, the files that its arguments name and what `read` names, and cannot write to your project. Where there is no sandbox, as on Windows, it runs without one, unless one is required.
- **A server** is reached under the [rules of the network](network.md), over `https`, or `http` in your own network. A redirect is not followed, and the key goes to no other address.
- **Nothing is kept.** A recording that has to be in a file is in a private folder, and goes when it became text. When Stewpot is killed, it can stay there until Stewpot starts the next time. Sound and text are not in a log, in telemetry or in an event.
- **The microphone goes off** on macOS and Linux however Stewpot ends. Two things escape: a recorder that puts itself into a process group of its own, and on a Mac, `killall -9 stewpot`. On Windows a recorder can go on when Stewpot is killed.
- **The recorder** does not run in the sandbox, as it needs the microphone. It gets none of your keys.
- [Masking](masking.md) does not see the sound. It sees the text when you send it.

## Limits

- A recording has at most 10 MiB and five minutes. WAV, FLAC, Ogg and MP3 are taken. Two are turned into text at a time.

> **Caution:** What a server costs is in no [usage](usage.md) and no budget. An administrator limits it with `locked` or `[network] only`; `[approved]` does not cover it.

## If something goes wrong

| Message | Cause | Do this |
| --- | --- | --- |
| `Nobody turns speech into text yet` | Nothing is set | See [Choose who does it](#choose-who-does-it) |
| `It does not work now: … is not there` | The program is not installed, or has another path | Install it, or correct `command` |
| `[dictation] needs {file} in args, where the program finds the recording` | `args` does not have `{file}` | Add it |
| `that is no recording that can be used; WAV, FLAC, Ogg and MP3 can` | Another type of file | Convert it |

## For programs

Use `dictation/get` and `dictation/transcribe`: see the [API reference](sdk-reference.md#dictation).
