# Themes

A theme is one small file with colours. It works in the terminal, the web app and the desktop app. There is no CSS in it, so
a theme from somebody else can change colours and nothing else. The built-in themes are in [the web app](web.md#themes).

[Plugins](write-plugins.md#themes-and-commands) can bring themes too.

## Make one

Put a file in the folder `themes` next to your `config.toml`, which is `~/.stewpot/themes/` unless you
[moved it](settings.md). Its name is what you choose it by: small letters, digits and hyphens, such as `dusk.toml`.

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

Then look at it, and choose it:

```sh
stewpot theme check dusk.toml     # says what is wrong, and shows a sample
stewpot theme                     # what is chosen, and what there is
stewpot theme dusk                # for the terminal
```

In a session, `/theme` has your themes in its list. In the web and desktop apps they are under **Settings**, **Appearance and
keys**. The terminal and each browser keep a choice of their own, and it counts at once. After a change to the file, choose the theme
again in the terminal, and load the page again in the browser.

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

What has no name here follows one of them: the bars of the timeline have the colours of `quiet`, `function`, `success` and `border`,
and the shades of the side are mixed from `side` and `on_side`. The terminal keeps its own background and usual text colour.

## What is refused

A theme that cannot be read is not used, and Stewpot says which two colours are too close:

```text
quiet on ground has a contrast of 3.12, and 4.5 is needed
```

The contrast is that of [WCAG 2](https://www.w3.org/TR/WCAG22/#contrast-minimum): 4.5 for text, and 3 for signs, borders of
controls, the frame of the focus and the main button. With `contrast = "high"` it is 7 for text, and 3 for lines too. The colours
that the terminal has are also compared with black and dark grey, or with white, because its background is not yours to set.

Refused are also colours and fields that Stewpot does not know, a base that does not fit the text, names with
characters that cannot be seen or that a built-in theme has, files of more than 16 KB, and links that lead out of the folder. With more than 100 files in
the folder none of them is used. `stewpot theme` and the settings of the web app list each file that was refused, and why.

## What counts more than a theme

- **Colour vision.** With a setting other than all colours, a theme keeps its backgrounds, text, borders, main button and side.
  States, changed lines, code and the bars of the timeline have the built-in colours made for that setting, and so has the frame of the focus
  with no colours at all. On a side with a colour of your own, what waits has the colour of its text. In the terminal all colours are
  the built-in ones for the setting. If those cannot be read on the backgrounds of your theme, the web app shows the built-in theme of its
  `base` and says so in the settings. `stewpot theme check` tells you before.
- **High contrast.** When your system asks for more contrast, or sets its own colours, the web app shows the built-in theme with high contrast
  instead of a theme without `contrast = "high"`. A terminal cannot tell, so choose one with high contrast there.

## When it is gone

If the file is deleted, renamed or cannot be used any more, the built-in theme of its kind is shown and you are told. In the terminal it is the usual
one. Your choice stays, so the theme is back when the file is.

A browser keeps the colours of the theme you chose, so that a page has them before it is drawn. The sign-in page never
shows them, and signing out deletes them. The window of the desktop app that lists your Stewpots, and its title bar, have the
built-in theme that yours is based on: what a page says about colours, which may be a page of another computer, must not hide anything there.

## Themes for other programs

There are many themes in the base16 and base24 formats, which are YAML files with 16 or 24 colours:

```sh
stewpot theme import ocean.yaml                # writes themes/ocean.toml, by the name in the file
stewpot theme import ocean.yaml --name sea
```

Many of them have comments and borders that are too faint. Such colours are made lighter or darker until they can be read, and each change is
shown. A file you have already is not written over.

## For programs

`theme/list` gives all themes and the files that were refused, and `theme/get` the colours of one: see the
[API reference](sdk-reference.md#themes). Both need the scope `read_events`.
