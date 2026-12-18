# Dictation

`/dictate` types what you say into the message box. Arko recognizes speech on the computer it
runs on and discards the recordings.

## In the terminal

In the full-screen view, `/dictate` or Ctrl+R starts dictation. While dictation starts or the
speech model loads, press Esc to cancel. Another Ctrl+R or `/dictate` has no effect.

Wait for "listening" on the status line before speaking. Tentative words appear dimmed after
the cursor. As they settle, they go into the message box.

Press Ctrl+R or Enter to stop recording. Edit the words in the box and press Enter to send them.
Esc cancels the recording and removes the words it added wherever they are. Anything you typed
in the meantime stays.

At the line prompt (`--repl`), `/dictate` prints the words as they settle until you press Enter,
then leaves them at the prompt to edit and send.

Arko uses the microphone on the computer running Arko. Over SSH, Arko tells you it's recording
from the remote computer's microphone.

## Favoured words

Each recording favours up to 300 words the model might otherwise misspell. Arko picks them in
this order:

1. Arko, Arko Studio, Telmo, Mesquite, GPUI, GPUI Kit, Capta, and Mesa Hills Research. These
   names always come first because a new session has no reason to prefer "Arko" over "Arco"
   before you mention it.
2. Words from this session and words you use across sessions. Arko alternates between the two
   sources to split the remaining space equally. If either source runs out of words, the other
   gets the rest.

Session words include identifiers, file names, and other names in the transcript
(`DictationOptions`, `Cargo.toml`, `gpt-6`). Arko also uses workspace folder and package names,
top-level files, and the session's models, skills, and worker profiles.

Across sessions, Arko uses distinctive words from earlier messages in `history.txt` in Arko's
folder. An app can supply additional words. These come first in the order the app gives them.

In both sources, recent and repeated words count most. Arko always excludes unpronounceable
strings like keys, hashes, and IDs. Recording starts immediately. Arko applies favoured words as
soon as they're ready. If a word sounds different from its spelling ("engine x" for nginx), the
model still writes what it hears.

Turn off `session_words` to use the model's own spelling for everything, including Arko's names.

## Paths and symbols

In English, Arko writes spoken symbols as characters in code and matches dictated paths to files
and folders in the workspace.

```text
So in source slash engine dot rs, add a dash dash dry dash run flag.
So in src/engine.rs, add a --dry-run flag.
```

Arko recognizes slash, backslash, dot, underscore, dash, hyphen, colon, and tilde. You can say
"double" or "triple" before any of them. In prose, phrases like "a dot on the map" and "and
slash or" stay as spoken.

Arko looks for signs that a phrase is code. Cues include a listed path, a file extension or
domain after a dot, a flag, two or more symbols, or a nearby word like "file". Arko substitutes
a listed path when you say a symbol in it and the words match the end of the path. It accepts
common names for path components, including "source" for `src` and "rust" for `rs`.

For each recording, the thread that prepares favoured words also lists workspace files and
folders. The list covers up to 20,000 names and 12 levels of folders. It respects `.gitignore`
and excludes hidden folders. Recording starts immediately and path matching starts when the list
is ready. Turn off `workspace_paths` to leave symbols and paths as the model writes them.

## Cleanup

Cleanup takes hesitations, repeats, and false starts out of what you dictate in English. Set
`cleanup` in `dictation.json`, or Cleanup in Arko Studio's Settings › Input.

| Level | What goes |
|---|---|
| `off` | Nothing, the default |
| `light` | Hesitations such as um and uh, and stutters such as "the the" |
| `medium` | Also repeats, false starts, and openers such as "So" or "I mean" |
| `full` | The same as `medium`, caught more often, with a 158 MB model |

With `medium` and `full`, words stay dimmed until you pause. The cleaned text then goes into the
box. Cleanup applies when the language is English or the system reports no language.

In English, Arko fixes punctuation and capitalization even with cleanup off. It keeps hesitations
and repeats with that setting. The other levels rejoin more sentences split by pauses
("The library stays open. Until nine." becomes "The library stays open until nine."). Cleanup
keeps favoured words and protects words that resemble fillers or repetitions. Examples include:

- Spoken symbols and adjacent words ("dash dash force")
- Units after numbers ("5 mm")
- Fillers mentioned as words ("strip the ums")
- List items that start with the same word ("better tests, better docs")

`full` uses Telmo's disfluency tagger (MIT or Apache 2.0). The tagger was fine-tuned from Ettin
encoder 68M on the AMI Meeting Corpus (CC BY 4.0).

As with the speech model, the first recording with `full` asks before downloading the tagger
from Telmo's GitHub releases. Arko stores it in `models/cleanup/disfluency-tagger-1/` in its
folder alongside a `NOTICE.txt` crediting the sources. The tagger stays in memory as long as the
speech model does. To remove it, delete `models/cleanup`.

## The speech model

On the first recording, Arko asks before downloading a model from Hugging Face. It checks the
download and saves the model with 8-bit weights under `models/speech/` in Arko's folder. Arko
converts Granite's weights to 8 bits. Parakeet comes in 8-bit format. A `NOTICE.txt` credits
the maker.

The status line shows download progress. You can still use the message box. Press Ctrl+R to
cancel while Arko downloads or prepares the model. Interrupted downloads resume where they
stopped. After the download, press Ctrl+R to start recording.

| Model | Languages | Download | On disk | Licence |
|---|---|---:|---:|---|
| [Granite Speech 5.0 470M TurboCTC](https://huggingface.co/ibm-granite/granite-speech-5.0-470m-turboctc) by IBM | English, French, German, Spanish, Portuguese, Italian, Japanese | 948 MB | 477 MB | Apache 2.0 |
| [Parakeet TDT 0.6B v3](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3) by NVIDIA | 25 European languages | 715 MB | 723 MB | CC BY 4.0 |

Arko chooses a model based on the system language (`LANG`). It uses Granite Speech except for
European languages that only Parakeet supports. The model stays in memory between recordings
until 10 minutes pass without one. Delete its folder to remove it.

## Settings

Arko reads `dictation.json` in its folder for each recording. All fields are optional.

```json
{
  "model": "automatic",
  "language": "fr",
  "idle_minutes": 10,
  "download": "ask",
  "session_words": true,
  "workspace_paths": true
}
```

| Field | Values |
|---|---|
| `model` | `automatic` (by the language), `granite`, or `parakeet` |
| `language` | The language you speak, such as `fr` or `pt-BR`, in place of the system's |
| `idle_minutes` | How long the model stays in memory after a recording |
| `download` | `ask` before downloading a missing model (the speech model or full cleanup's), or `automatic` |
| `session_words` | `true` to favour [these words](#favoured-words), or `false` to favour none |
| `leave_out_secrets` | `true` to leave secrets out of the favoured words, `false` by default |
| `workspace_paths` | `true` to write [spoken symbols and paths](#paths-and-symbols) as code, or `false` to leave them as the model writes them |
| `cleanup` | `off`, `light`, `medium`, or `full`, for what [cleanup](#cleanup) takes out |

`leave_out_secrets` excludes values marked as secret by their context but keeps the names. It
excludes values after password, key, or token names (`API_KEY=…`, `password: …`, `--token …`),
`Authorization` and `Cookie` headers, `Bearer`, `sshpass -p`, `mysql -p`, and `curl -u`. It also
excludes email addresses, user names in URLs, and PEM blocks. Arko can't distinguish an unmarked
secret like `Cookies$123` from an ordinary word.

## Building with dictation

Dictation is in builds with the `dictation` feature.

```bash
cargo install --path . --features dictation
```

Builds with dictation need Rust 1.97 or later. On Linux, the microphone needs PulseAudio or
PipeWire with `pipewire-pulse`. `ARKO_DICTATION_WAV=clip.wav` plays a WAV file in real time in
place of the microphone.

In an app, get the service with `arko::dictation::DictationService::shared`. Call
`DictationService::open` with the options and a `Sink` to deliver events to the recording
client. Supply audio with `Dictation::push` or `Dictation::record`. Keep the `Dictation` until
`Done` or `Failed` arrives because dropping it cancels the recording.

`arko::dictation::favour_session_words` prepares favoured words and workspace paths on a
separate thread and sends them to the dictation when ready. `favour_session_words_with` also
runs a closure on that thread. Use it to supply your app's words in order of preference, for
example from a user dictionary.
