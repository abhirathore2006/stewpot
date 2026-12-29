# Themes

A theme is one small file with colours for the terminal, the web app and the desktop app.

**Applies to:** all three. There is no CSS in a theme, so one from somebody else can change colours and nothing else.

The built-in themes are `auto`, `light`, `dark`, `light-high-contrast` and `dark-high-contrast`: see [the web app](web.md#themes). [Plugins](write-plugins.md#themes-and-commands) can bring themes too.

## Make one

1. Write a file such as `dusk.toml`. Its name is what you choose it by: small letters, digits and hyphens.

<!-- file: a theme -->
```toml
name = "Dusk"            # shown in lists, up to 40 characters
base = "dark"            # or "light"
# contrast = "high"      # based on the theme with high contrast, and held to more

[colors]
ground = "#1e1a2b"
surface = "#272238"
hover = "#332c48"
code = "#191524"
text = "#ece7f5"
quiet = "#b9aed0"
line = "#3f3756"
border = "#8d80ab"
accent = "#c9b6ff"
on_accent = "#1e1a2b"
focus = "#ffc2e2"

side = "#14101f"
on_side = "#ece7f5"
side_quiet = "#b9aed0"
side_attention = "#ffc49a"

attention = "#ff8a4c"
on_attention = "#1e1a2b"
warning = "#ffb084"
running = "#f0cf6a"
success = "#8fdcaa"
danger = "#ffb3c4"

added = "#8fdcaa"
removed = "#ffb3c4"
added_line = "#1f3d36"
removed_line = "#4a2536"
added_word = "#285045"
removed_word = "#5e2e43"

comment = "#c9c0de"
string = "#a5e3b8"
keyword = "#f0b4e4"
number = "#ffc49a"
type = "#a9d3ff"
function = "#cfc8ff"
```

2. Check it. Stewpot says what is wrong, and shows a sample.

   ```sh
   stewpot theme check dusk.toml
   ```

   ```text
   dusk can be used: Dusk, dark
   ```

3. Move it into the folder `themes` next to your `config.toml`, which is `~/.stewpot/themes/` unless you [moved it](settings.md). `stewpot theme` shows the folder, and lists it below **Your own**.
4. Choose it. In the terminal:

   ```sh
   stewpot theme dusk
   ```

   In a session, use `/theme`. In the web and desktop apps, go to **Settings**, **Appearance and keys**.

The terminal and each browser keep a choice of their own. After a change to the file, choose the theme again in the terminal, and load the page again in the browser.

## The colours

Leave out what you like: it comes from the built-in theme of the same `base`. A colour is written as `#1d3b4a`, and in no other way.

| Colour | What has it | In the terminal |
| --- | --- | --- |
| `ground` | Behind the page | Text on the colour of `warning` |
| `surface` | Behind lists, cards, the message box and the panel | |
| `hover` | Behind what you point at or chose | Behind your messages |
| `code` | Behind code | |
| `text`, `quiet` | Text, and text that matters less | `text` on a coloured background |
| `line`, `border` | Lines between things, and borders of fields and buttons | |
| `accent`, `on_accent` | The main button, and the text on it | `accent` for the prompt, the pot, headings and auto mode, if it can be read there; if not, `warning` |
| `focus` | The frame around what has the keyboard | |
| `side`, `on_side`, `side_quiet`, `side_attention` | The list of sessions: its background, its text, text that matters less, and what waits for you | |
| `attention`, `on_attention` | The pot while something waits for you and the count of what waits, and the number on it | |
| `warning` | Text that something waits for you | The same, and warnings |
| `running`, `success`, `danger` | What runs, went well, or failed | `success` and `danger` |
| `added`, `removed` | The signs and counts of changed lines | |
| `added_line`, `removed_line` | Behind changed lines | The same |
| `added_word`, `removed_word` | Behind the words that changed in them | |
| `comment`, `string`, `keyword`, `number`, `type`, `function` | Parts of code | `number` for code in text, `function` for links and plan mode |

What has no name here follows one of them: the bars of the timeline have the colours of `quiet`, `function`, `success` and `border`, and the shades of the side are mixed from `side` and `on_side`. The terminal keeps its own background and usual text colour.

## What is refused

- **Colours that are too close.** The contrast is that of [WCAG 2](https://www.w3.org/TR/WCAG22/#contrast-minimum): 4.5 for text, and 3 for signs, borders of controls, the frame of the focus and the main button. With `contrast = "high"` it is 7 for text, and 3 for lines too. Colours that the terminal has are also compared with usual backgrounds of terminals.
- **Colours and fields that Stewpot does not know**, and a base that does not fit the text.
- **Names** with characters that cannot be seen, or that a built-in theme has.
- **Files** of more than 16 KiB, and links that lead out of the folder. With more than 100 files in the folder, none of them is used.

`stewpot theme` and the settings of the web app list each file that was refused, and why.

## What counts more than a theme

- **Colour vision.** With a setting other than all colours, a theme keeps its backgrounds, text, borders, main button and side.
  States, changed lines, code and the bars of the timeline have the built-in colours made for that setting, and so has the frame of the focus
  with no colours at all. On a side with a colour of your own, what waits has the colour of its text. In the terminal all colours are
  the built-in ones for the setting. If those cannot be read on the backgrounds of your theme, the web app shows the built-in theme of its
  `base` and says so in the settings. `stewpot theme check` tells you before.
- **High contrast.** When your system asks for more contrast, or sets its own colours, the web app shows the built-in theme with high contrast
  instead of a theme without `contrast = "high"`. A terminal cannot tell, so choose one with high contrast there.

## Import a theme

Many themes for other programs are in the base16 and base24 formats, YAML files with 16 or 24 colours.

```sh
stewpot theme import ocean.yaml
```

```text
Wrote /home/ada/.stewpot/themes/ocean.toml
Colors that were too close to what is behind them:
  border: #65737e is now #8e98a0
  comment: #65737e is now #b4bbc0
```

Colours that are too faint are made lighter or darker until they can be read, and each change is shown. `--name NAME` gives it another name.

## If something goes wrong

| Message | Cause | Do this |
| --- | --- | --- |
| `quiet on ground has a contrast of 2.90, and 4.5 is needed` | Two colours are too close | Make one lighter or darker |
| `Your theme dusk is not there any more, so the usual colors are shown` | The file was deleted, renamed, or cannot be used any more | Bring it back, or choose another. Your choice stays, so the theme is back when the file is |
| `you have a theme ocean already` | An import does not replace a file | Use `--name` |

## Where it is kept

A browser keeps the colours of the theme that you chose. The sign-in page never shows them, and signing out deletes them. The window of the desktop app that lists your Stewpots, and its title bar, have the built-in theme that yours is based on.

## For programs

`theme/list` gives all themes and the files that were refused, and `theme/get` the colours of one: see the [API reference](sdk-reference.md#themes). Both need the scope `read_events`.
