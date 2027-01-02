<p align="center"><strong>Emptiness</strong> is a small coding agent that runs in your terminal.</p>

<p align="center">
  <img src=".github/screenshot.svg" alt="Emptiness in a terminal" width="80%" />
</p>

<p align="center"><a href="https://antinomylabs.com/emptiness">antinomylabs.com/emptiness</a> · <a href="https://antinomylabs.com/research/emptiness-technical-report">Read the report</a> · <a href="https://github.com/AntinomyLabs/Emptiness-Benchmarks">Benchmark data</a></p>

The model gets one tool, `bash`, and a context it can edit itself. Commands run in a sandbox: the agent works freely inside your project and asks before it goes online or changes anything else.

Written in Rust. Works with Claude, OpenAI and DeepSeek models.

The idea comes from [FreeHand](https://github.com/microsoft/FreeHand) by Microsoft and its [paper](https://arxiv.org/abs/2612.02442): one tool, a short prompt, and a model that looks after its own context. Emptiness implements it anew in Rust. Beyond that, we are working on the engineering around it, such as sandboxing, cost and reliability, and use further research to make the whole system more efficient and to find out what else this approach can do. The project is under active development.

> [!NOTE]
> Emptiness is experimental. Giving the model nothing but `bash` can save a lot of tokens, but that depends on how capable the model is: a weaker one may need more attempts and end up using more. The sandbox works on macOS, and on Linux with bubblewrap.

## Quickstart

With [Homebrew](https://brew.sh), on Macs with Apple silicon and on Linux:

```shell
brew install antinomylabs/tap/emptiness
```

Without it, on Linux, take the program from the [latest release](https://github.com/AntinomyLabs/Emptiness/releases/latest). It runs on any distribution that has bash:

```shell
mkdir -p ~/.local/bin
curl -fL "https://github.com/AntinomyLabs/Emptiness/releases/latest/download/emptiness-linux-$(uname -m)" -o ~/.local/bin/emptiness
chmod +x ~/.local/bin/emptiness
```

On other Macs, or to build it yourself, install it with Rust 1.94.1 or newer:

```shell
cargo install --locked --git https://github.com/AntinomyLabs/Emptiness emptiness
```

Start it in the directory you want to work in:

```shell
cd /path/to/project
emp
```

Without Homebrew, the command is `emptiness`.

On Linux the sandbox is bubblewrap: install the package `bubblewrap` first. Without it, Emptiness starts only with `--yolo`, and then commands have all of your permissions.

Run `/login` and choose a provider:

| Provider | Sign in with | Or set |
|---|---|---|
| Claude | Claude Console account or API key | `ANTHROPIC_API_KEY` |
| DeepSeek | API key | `DEEPSEEK_API_KEY` |
| OpenAI | API key | `OPENAI_API_KEY` |
| ChatGPT (OAuth) | ChatGPT account with a paid plan, in the browser | |
| Vercel AI Gateway | API key | `AI_GATEWAY_API_KEY` |

Sign-ins are kept in the macOS Keychain; on other systems, in a file only you can read. Usage is billed at API rates, except with ChatGPT. Signing in with a Claude subscription is not supported.

With ChatGPT, the models of OpenAI count against the limits of your plan, and nothing is billed. This is the sign-in that OpenAI offers to open programs, [Sign in with ChatGPT](https://developers.openai.com/siwc/token-sharing-open-source/). `/logout` ends it, and so can you in the settings of ChatGPT. When the limit is reached, Emptiness says so and stops: it never goes on with an API key by itself. You can be signed in to OpenAI and ChatGPT at the same time. `--model gpt` then uses the plan, and `openai:gpt` the key.

The gateway has DeepSeek V4.1 Flash in two fixed versions, `1214` and `1017`, and pays for them from the Token Pass of your team if it has one. With an ordinary key it goes on with your credits when the pass is used up; a key that is restricted to the Token Pass stops instead. `/model` lists the other models your key can use, except for Claude, which needs a sign-in of its own.

Any other server that speaks the Claude Messages format works too, such as a gateway or one that runs an open model. Name it in the environment:

```shell
export EMPTINESS_SERVER_URL=http://localhost:8000
export EMPTINESS_SERVER_MODEL=zai-org/GLM-5.3-Flash
export EMPTINESS_SERVER_API_KEY=...            # any word, if the server wants none
export EMPTINESS_SERVER_WINDOW=200000          # the size of its context, in tokens
export EMPTINESS_SERVER_MAX_TOKENS=32000       # its longest reply, thoughts included
export EMPTINESS_SERVER_IMAGES=off             # only if the model cannot see images
```

It is then the model Emptiness starts with. The window and the longest reply may be left out if these numbers fit. Prices are not known there, so the cost stays at $0.00.

When a safety classifier of Claude declines a request, an older Claude model answers for the rest of the turn, and a line says which one. Some refusals are meant to stand, and end the turn.

## Usage

```shell
emptiness "fix the failing tests"    # start with a task
emptiness -c                         # resume the last session in this directory
emptiness -r                         # choose an earlier session
emptiness -p "explain this repo"     # print the answer and exit
```

With `-p`, what comes through a pipe or from a file is added to the message, as in `git diff | emptiness -p "review this"`, and `-p -` takes it as the message. In a shell loop that reads its lines from a file, add `< /dev/null`, or the first run takes the rest of them.

| Option | |
|---|---|
| `--model` | `opus` (default), `sonnet`, `fable`, `deepseek`, `gpt`, a full model ID, or a part of one such as `1017`; `vercel:1017` is the one of that provider (`claude`, `deepseek`, `openai`, `chatgpt` or `vercel`) |
| `--effort` | `low`, `medium`, `high` (default), `xhigh`, `max`; DeepSeek knows `low`, `high` and `max` |
| `--sandbox` | `read-only`, `workspace` (default), `yolo` |
| `--yolo` | The same as `--sandbox yolo`: no sandbox and no questions |
| `--network` | Let sandboxed commands use the network |
| `--search` | Let the model search the web with `-p` too, where it cannot do that otherwise |
| `--add-dir DIR` | Make another folder writable; can be repeated |
| `--time-limit TIME` | How long the work may take, such as `15m`: the model is told, and hears it when a fifth is left, but nothing ends the work then |
| `--budget DOLLARS` | With `--print`: end the work when it has cost that much |

Type `/` for the commands and choose one with the arrow keys. `/model`, `/effort`, `/sandbox`, `/workspace` and `/resume` open a list.

| Command | |
|---|---|
| `/new`, `/resume` | Start a new session, or go back to an earlier one |
| `/model`, `/effort` | Choose the model and how much it thinks; remembered for next time. `/model` lists the models under their providers, and choosing one is also how you change the provider. The lists come from those you are signed in to, so a new model is there as soon as they have it |
| `/context` | Show what fills the context; `/context edit` opens it in your editor |
| `/compact` | Make the context shorter now: the model writes a summary of it. What you said stays word for word, and so do the last rounds. `/compact the login bug` says what matters most in it |
| `/history` | Read everything that happened in the session, in your pager |
| `/copy` | Copy the last answer |
| `/btw QUESTION` | Talk on the side, also while the agent works. It opens a small window with an input of its own; `/btw` alone brings the last talk back, and `/btw /new` starts over |
| `/recap` | Say in a sentence or two where things stand; `/recap off` and `/recap on` choose whether that also comes by itself |
| `/guess` | Switch the guess of your next message off, or on again |
| `/mouse` | Take the mouse from the terminal: what you mark is copied, the wheel scrolls, and a click opens a thought or an output, chooses from a list or puts the cursor in the input; remembered for next time |
| `/undo`, `/redo` | Take back the last turn, what was said and what changed in files, or bring it back |
| `/jobs` | Show what commands left running, such as a server, and end it |
| `/workspace` | Show, add or remove writable folders |
| `/sandbox` | Choose what commands may do, and open or close the network and the web search |
| `/yolo` | Turn the sandbox and all questions off, or back on |
| `/login`, `/logout` | Sign in, or remove the stored sign-in. For DeepSeek the list shows your balance |
| `/help`, `/quit` | Show all commands and keys, or leave |

| Key | |
|---|---|
| Enter | Send. While the agent works, the message waits for the current command; Up takes it back |
| Shift+Enter, Ctrl+J | New line |
| `@` | Find a file by part of its name |
| `!` | At the beginning: run the rest as a command yourself, outside the sandbox, unless it was pasted. The model reads what it printed with your next message |
| Ctrl+V | Add the image in the clipboard; or drop an image file on the window |
| Ctrl+S | Put the text aside to send something else first, or bring it back |
| Up, Down | Earlier messages, also from previous sessions |
| Ctrl+R | Search earlier messages |
| Ctrl+G | Write the message in your editor |
| Ctrl+T | Show or hide what the model thinks (DeepSeek, and OpenAI in summary), since your last message |
| Ctrl+O | Show long commands, outputs and changes whole, or shorten them |
| Tab, → | Take the guess that stands in the empty input; Esc takes it away. While the window of `/btw` is open, Tab goes there and only → takes the guess |
| Esc | Stop; twice to clear the input |
| Ctrl+C | Stop; twice to quit |
| `?` | Show all keys |

The model can ask for several commands at once. They run one after another, so that a later one can build on an earlier one. Commands appear while the model writes them, and the last lines of what they print while they run. A thought is shown as its first line; with the mouse, a click opens it, or the rest of an output, and another closes it. Under each command, its changes to files are shown with added lines in green and removed lines in red. They are found by comparing the files a command names before and after it runs, so a file it changes without naming it, as a formatter does, is not listed.

What Emptiness says to a command, and a question that you have answered, go away with your next command or message, or with Esc. When something has changed, a line about it stays. Without the mouse, what your terminal has scrolled away already stays too.

When the connection fails, Emptiness tries again by itself, for about a quarter of an hour if the service cannot be reached. A reply that broke off starts over, and a command that was only half written is never run. A connection can also go without any sign, as behind a proxy or after your computer slept. When nothing has come for 20 seconds, the line above the input says `WAITING FOR THE MODEL`. After three minutes without anything Emptiness asks again. While the model may be thinking without showing it, it waits three times as long; press Esc to stop sooner. A slow service gets twice the time after each such try, and less again once it is quick. What a service sends only to keep the connection open counts as a sign of life for 20 minutes.

The window of `/btw` stands beside the conversation, or below it if the terminal is narrower than 100 columns or has the mouse. It stays open while the work goes on, and what you type there goes on with that talk. `tab` or a click takes you from one to the other, and `esc` closes it. The model answers with the conversation before it, but nothing of the talk stays in the context. `/new` in this window starts over.

For such an answer the model can look something up, with commands and with `search`, while the work goes on. These commands only read, also after `/yolo`: they cannot change your files or the context, and they get no more access than that. They reach the network if you have opened it for the session, or after `/yolo`. If you want to be asked before the first search, that happens in this window; what you allow there holds for the work too. Each ends after 45 seconds, and there are at most eight rounds of them for a question. The window shows what is looked up, and closing it ends that. Where there is no sandbox, the model answers from what it knows.

`/undo` takes back the last turn as if it had never been: the model forgets it, the files of your project are as they were before it, and your message is in the input again, to be changed and sent once more. It can be repeated for earlier turns, also after a restart, and the prompt cache stays valid. `/redo` brings a turn back until you send something new.

Every change to a file counts, whether a command named the file or not, and what git tracks counts even where it would be ignored. A file that changed since then is left alone, and the model is told. What you change yourself while a turn runs counts as part of it; `/redo` brings it back. Other effects of commands stay, on a database or a server for example. Not covered are files git ignores, files over 5 MB, files outside the folder you started in, and folders with more than 20,000 files or 300 MB. When a turn changed a file over 5 MB that was there before, `/undo` names it. In a folder that holds several repositories, only those named in a command are covered, and Emptiness says so when it starts. The copies, of files and of the context, are kept in `~/.emptiness/files.git`, apart from your own repository; you can delete that folder at any time.

A long text that you paste is shown as `[Pasted 120 lines]` and sent whole.

If you leave for more than four minutes after a turn, a line sums up what you wanted, how far that is and what comes next. The model is asked for it on the side, once after each turn and only while the conversation is still in the cache, so it costs little: for what was said before, a tenth of the usual price or less. Claude keeps a conversation for five minutes from the beginning of a request, so there is no such line after a reply that took about a minute or more. Nothing of it stays in the context. `/recap off` ends it.

After a turn the model also guesses what you may want to say next, such as to fix what it found or to commit. The guess stands in the empty input in grey: Tab puts it there to be changed or sent, and nothing is sent by itself. It is asked for on the side as well, only while the conversation is in the cache, and costs about as much as a short answer. When the model has no good guess, the input stays as it is. `/guess off` ends it.

When the agent finishes or has a question while you are in another window, the terminal notifies you. The title of the tab says how it stands: `●` while it works, `?` when it has a question, `○` when it is your turn.

<details>
<summary>Environment variables</summary>

| Variable | |
|---|---|
| `EMPTINESS_MODEL`, `EMPTINESS_EFFORT`, `EMPTINESS_SANDBOX` | Defaults for the options above |
| `EMPTINESS_HOME` | Where sessions and settings are kept; `~/.emptiness` by default |
| `EMPTINESS_THEME` | `light` or `dark`; detected from the terminal by default |
| `EMPTINESS_MOTION` | `off` stops everything that moves by itself, and text and turned pages jump instead of gliding |
| `EMPTINESS_KEEP_CACHE` | `off`, or the number of seconds between cache refreshes (240); only for Claude |
| `EMPTINESS_CONTEXT` | How large the context may get, in tokens (512000), see below |
| `EMPTINESS_SERVER_URL` and others | A server of your own, as described above |
| `PARALLEL_API_KEY` | A key for the web search, see below |
| `ANTHROPIC_BASE_URL`, `DEEPSEEK_BASE_URL`, `AI_GATEWAY_BASE_URL` | Another server in the place of Anthropic's, DeepSeek's or the gateway; it has to speak the Claude Messages format. A key in the environment is then used before a stored one |
| `OPENAI_BASE_URL` | The same for OpenAI; the server has to speak the Responses format |

</details>

## Sandbox

The workspace is the git repository you start in, or the current directory if there is none. Your home directory is never used as a workspace.

| In `workspace` mode | |
|---|---|
| Read files | Allowed, except Emptiness's sign-ins, the macOS Keychain and the journals of sessions |
| Write in the workspace and temporary folders | Allowed |
| Write anywhere else | Asks first |
| Search the web and read pages with `search` | Allowed, unless you turn it off |
| Start servers and connect to them on this computer | Allowed |
| Use the network | Asks first |
| Change git config or hooks | Asks first |

When a command needs more, you see the full command and the reason, and can allow it once, allow it for the session, or refuse. In `read-only` mode a command that leaves the sandbox is asked about every time. If it needs to leave the sandbox for a program such as a browser, you can let out only that program for the session: the rest of the command stays inside. For more work in another repository, the agent asks you to open it first, with `/workspace add DIR`. With `-p` there is nobody to ask, so those commands are not run.

A command can leave something running, such as a development server: later commands can use it, and the agent can end it when it is no longer needed. The status line counts these jobs, `/jobs` lists and ends them, and when you quit you are asked whether they should go on. A program that makes itself a daemon is not among them: it goes on until someone ends it.

A command that takes longer than two minutes does not hold anything up: it goes on, and the agent sees what it has printed so far, and how long ago that was if it has gone quiet, and decides whether to wait, to do something else or to end it. If you send a message while a command runs, the agent reads it after a few seconds and the command goes on. The agent can also end its turn in the meantime. It continues by itself when the command is over. A command that has printed more than a gigabyte is ended.

In `yolo` mode there is no sandbox and nothing is asked. Use it only where nothing can be lost, such as in a virtual machine. It ends when you type `/yolo` again or leave the program.

The status line always shows how far commands reach: grey for `read-only` and `workspace`, yellow for an open network or a program that was let out, red for `yolo`. Commands that were allowed more are marked in yellow.

Limits are enforced by the system for the command and everything it starts: Seatbelt on macOS, bubblewrap on Linux. On other systems, Emptiness only starts with `--yolo`, which gives commands all of your permissions.

Good to know:

- Commands can read files outside the workspace, also what earlier sessions left in `~/.emptiness`, such as your messages. Once the network is open, they can also send what they read. What the model searches for, and the addresses it opens, leave your computer too. A page or a file could talk the model into putting something private there: if that worries you, use `/sandbox search off`.
- No command gets the environment variables of the providers, which begin with `ANTHROPIC_`, `DEEPSEEK_`, `OPENAI_`, `AI_GATEWAY_`, `PARALLEL_` or `EMPTINESS_SERVER_`: not in the sandbox, not outside it, not with `--yolo`. A program that needs one has to get it another way. This is no guarantee, because commands can still read a key in a file such as `~/.zshrc`, the variables a container was started with, or on macOS those of your other programs that are running. `/login` is the safer way.
- A command or program you allow to leave the sandbox can do what you can, which includes reading your sign-ins. A program that is let out may also be told by a command to start others.
- A command you allow finds programs by name only where no other command could have put them. What it names by a path, such as a script in the project, is as the agent left it: look at it first.
- Git config and hooks are protected in the workspace and in repositories directly inside it. Repositories nested deeper, or created by the agent, are not covered, and neither are hooks that `core.hooksPath` keeps among the files of the project, as Husky does.
- Downloading new Cargo or Go dependencies writes to your home directory, so it needs to leave the sandbox. npm, pip and uv only need the network.
- On macOS, commands reach every server on your computer, also those of your other programs, such as a database. If one of these is a proxy, a command that names it gets to the network without asking. The usual variables for a proxy, such as `HTTPS_PROXY`, are only passed on once the network is open.
- A server that listens on every address can also be reached by others in your local network, as when you start it yourself.
- On macOS, Chromium without a window works inside the sandbox, so the agent can test a page and take pictures of it with Playwright without asking. Chrome and other browsers need to leave it.
- Docker does not work inside the sandbox.
- On Linux, commands share processes of their own: they can end what an earlier command left running, but see none of your programs. Without the network they share a localhost of their own as well: they reach the servers that commands started, but none of yours, and you cannot reach theirs. No single program can be let out. Bubblewrap cannot keep a command from making files that are not there yet: a repository where the workspace has none, a submodule, or a `commondir` that points git elsewhere. Git would take settings from those.
- On Linux, commands cannot use Unix sockets, which could lead out of the sandbox. Python 3.14 and newer uses them for `multiprocessing`, unless a program asks for the start method `fork`; otherwise it needs to leave the sandbox.

## Editing files

There is no tool for it: the model writes files with `bash`. For changes to a part of a file its commands find a small program, `edit`, that replaces lines only if they are in the file exactly once. Otherwise it changes nothing, says what is there instead, and fails, so that a mistake does not go unnoticed.

## Images

Images are shown where they come up: those you add, those the model looks at, and those it has for you, such as a chart it drew. kitty, Ghostty, WezTerm, iTerm2 and the terminal of VS Code show them as they are. Others show them in coarse coloured points, and so does tmux. One with more than 25 million pixels is only named.

There is no tool for images either. To look at one, the model runs a small program, `look`, and the image comes to it with the output of the command. To show you one, it names the file in its answer, in Markdown.

Large images are made smaller, to 2000 pixels at most. When there are too many for one request, the oldest are no longer sent, and the model is told where they are. `deepseek-v4-pro` cannot see images; the other models can.

## Web search

The model looks things up with a small program as well: `search 'a question' 'keywords'` prints what pages say about it and where they are, `search URL 'a question'` prints what one page says about it, and `search URL` prints a page as text. It works like any other command, so a long page can go into a file or through `grep` instead of into the context.

The searches are done by [Parallel](https://parallel.ai), which receives what is searched for and the addresses of the pages. Commands get no network for it: Emptiness itself asks Parallel. The model can do this without asking you. After `/sandbox search off` you are asked before the first search of a session instead, also in later sessions, until `/sandbox search on`. In `yolo` mode nothing is asked. With `-p` the search is off unless you give `--search`, so that a benchmark does not find its answers on the web by accident.

It works without an account, a few searches at a time. With `PARALLEL_API_KEY` set, more are possible, and Parallel charges your account for them. Emptiness does not count that in what a session costs.

## Context

The conversation is stored in a JSON file that the model can read and edit with `bash`. It decides what to drop, shorten or rewrite. After every round it is told the context size and the time. What the work costs is shown to you, not to the model.

All of a context is paid for in every round, and most of it was needed only once. So there are three steps before the window is full. For a window of a million tokens they are:

| Context | |
|---|---|
| 256,000 tokens | The model is asked whether all of it is still useful, and again at 384,000 |
| 512,000 tokens | Emptiness takes out what can be found again: old outputs, long commands and thoughts |
| 900,000 tokens | The model writes a summary of what it needs to go on, which takes the place of the rest |

In a smaller window each step comes at the same share of it. `EMPTINESS_CONTEXT` sets another number of tokens for the second step, and the model is asked at a half and at three quarters of that.

What you said stays word for word in all of them. The last commands and their outputs stay too, about a quarter of what the second step allows and never less than the last round. The second step follows a rule and asks no model: in the place of an older output is the name of the file that has all of it. The third step is like the one of Claude Code. The summary is asked for right after the conversation, which comes from the cache. If there is none, because the request fails or does not fit, old commands go by rule. `/compact` asks for such a summary whenever you want: then at most 20,000 tokens of the last rounds stay, and without a summary the context stays as it is.

After a pause so long that nothing is in the cache any more, the next request pays for the whole context whatever is in it. If that is 256,000 tokens or more, the second step comes then already, because it costs nothing extra.

- An edit makes everything after its first change uncached once.
- If an edit leaves the file unusable, the previous version is kept and the model is told why.
- If the API rejects an edited context, the last accepted version is restored.
- Removed messages are kept in `~/.emptiness/trace`. When the model removes something you said, the interface names it.

Because the context is the model's to change, what happened is recorded separately: every message, thought, command with its result, change to a file as a patch, edit of the context, note from the harness and request that had to be sent again, and for every round and every summary the tokens, the cost and who answered. `/history` shows it, except for the notes and the requests that were sent again, and `emptiness -c` prints the part since your last 50 messages. The file is `~/.emptiness/trace/<session>/journal.jsonl`; commands in the sandbox can neither read nor change it.

What was sent before comes from the prompt cache and costs a fraction. Editing it means that everything after the edit has to be paid in full once; the model is told how many rounds it takes until that pays off. Messages that are only added, such as an image, leave the cache as it is, and so does updating Emptiness in the middle of a session.

Another model, or the same one at another provider, has nothing of the conversation in its cache. When that makes the next request dearer, Emptiness asks first, and offers a new session instead. A session that you take up again keeps the model it had, unless you name one with `--model` or in the environment, or are no longer signed in to its provider. New sessions get the one you chose last, and so does every run with `-p`.

The status line names the model, and with sign-ins at more than one provider also who serves it, such as `VIA VERCEL`. It shows how much of the last request came from the cache, and `/context` has the numbers for the whole session. While the model works, the line above the input says how fast its last reply was written, in tokens a second, and below the answer that is said for the whole turn. The time counts from the first piece of a reply, or from the request where the thoughts are not shown, as with Claude and OpenAI. When a large part was not found there, a line says how much was paid for it and why. Claude forgets its cache after five minutes, so it is refreshed while a long command runs, for as long as that is cheaper than writing it again. OpenAI keeps it for at least half an hour, DeepSeek for hours.

`/effort` leaves the cache as it is with Claude and OpenAI, which take the change inside the conversation; only Sonnet 5 does not. DeepSeek reads the effort at the beginning of every request, so a change there probably costs the whole cache, and Emptiness says how much that is.

The cost is an estimate from list prices. A Token Pass counts DeepSeek at lower ones. DeepSeek charges twice as much at peak hours, which is taken into account, except that public holidays in China are counted as working days. OpenAI charges twice as much for what is sent, and half as much again for the reply, once more than 272,000 tokens are sent; that is counted too. With a ChatGPT plan the line below the input says `CHATGPT PLAN` in place of a cost: how much of the plan is used, OpenAI shows only to you, at [chatgpt.com/settings/usage](https://chatgpt.com/settings/usage).

Sessions are kept in `~/.emptiness`, and each can be open in one window at a time. They contain command output and changed files, which may include sensitive data.

## Development

```shell
git clone https://github.com/AntinomyLabs/Emptiness
cd Emptiness
cargo test --workspace
```

To build programs for Linux that run on any distribution, for `x86_64` and `aarch64`, on a computer with Docker:

```shell
./scripts/build-linux.sh
```

`./scripts/build-macos.sh` builds the one for Macs with Apple silicon, on such a Mac.

The programs for Linux end up in `target/linux`, and need only bash to be installed where they run. Without git, `/undo` is not available.

Work goes to the branch `dev`, and to `main` once it is stable. GitHub runs the tests on macOS and Linux for every push to either and for every pull request. A release is made from `main`, there too: under Actions, Release, "Run workflow", choose `patch`, `minor` or `major`. If the tests pass, the version goes up, and the programs are built, published and given to Homebrew.

[`scripts/harbor_agent.py`](scripts/harbor_agent.py) runs them on the tasks of a benchmark with [Harbor](https://docs.harborframework.com). It says how.

To try the interface without an account, start the mock server:

```shell
cargo run --example mock -- 8123
```

Then, in another terminal:

```shell
ANTHROPIC_BASE_URL=http://127.0.0.1:8123 ANTHROPIC_API_KEY=test cargo run -- --model opus
DEEPSEEK_BASE_URL=http://127.0.0.1:8123 DEEPSEEK_API_KEY=test cargo run -- --model deepseek
```

| | |
|---|---|
| [`crates/core`](crates/core/src) | The agent, without any interface |
| [`agent.rs`](crates/core/src/agent.rs) | The loop: send the context, run commands, add their output |
| [`agent/request.rs`](crates/core/src/agent/request.rs) | Getting a reply, and what is done when that fails |
| [`agent/commands.rs`](crates/core/src/agent/commands.rs), [`bash.rs`](crates/core/src/bash.rs) | Who may run a command, and running it |
| [`agent/notes.rs`](crates/core/src/agent/notes.rs) | What the model is told besides the output of commands |
| [`message.rs`](crates/core/src/message.rs), [`transcript.rs`](crates/core/src/transcript.rs) | One message, and the context file with the edits the model makes to it |
| [`agent/room.rs`](crates/core/src/agent/room.rs), [`agent/summary.rs`](crates/core/src/agent/summary.rs), [`shorten.rs`](crates/core/src/shorten.rs) | When a context is too large, and what goes then |
| [`agent/aside.rs`](crates/core/src/agent/aside.rs), [`agent/reader.rs`](crates/core/src/agent/reader.rs) | Questions on the side, and what can be looked up for them |
| [`journal.rs`](crates/core/src/journal.rs) | What happened, whatever the model does to its context |
| [`sandbox.rs`](crates/core/src/sandbox.rs) | What commands may do, with [Seatbelt](crates/core/src/sandbox/macos.rs) or [bubblewrap](crates/core/src/sandbox/linux.rs) |
| [`jobs.rs`](crates/core/src/jobs.rs) | What commands leave running, and how it ends |
| [`programs.rs`](crates/core/src/programs.rs) | Which program of a command could be let out of it |
| [`changes.rs`](crates/core/src/changes.rs) | Which files a command changed |
| [`undo.rs`](crates/core/src/undo.rs) | Taking back what a turn changed |
| [`edit.rs`](crates/core/src/edit.rs), [`look.rs`](crates/core/src/look.rs), [`search.rs`](crates/core/src/search.rs) | The programs with which commands edit files, show images to the model and search the web |
| [`picture.rs`](crates/core/src/picture.rs) | Images, in a form that belongs to no provider |
| [`auth.rs`](crates/core/src/auth.rs), [`keychain.rs`](crates/core/src/keychain.rs) | Sign-ins and where they are kept |
| [`variables.rs`](crates/core/src/variables.rs) | Keeping sign-ins in environment variables from commands |
| [`provider.rs`](crates/core/src/provider.rs) | What the loop needs from a provider; one file for each in [`provider/`](crates/core/src/provider) |
| [`crates/tui`](crates/tui/src) | The terminal interface |
| [`app.rs`](crates/tui/src/app.rs) | The state of the screen, and how it changes with what the agent does |
| [`app/keys.rs`](crates/tui/src/app/keys.rs), [`app/mouse.rs`](crates/tui/src/app/mouse.rs) | What the keys and the mouse do |
| [`app/draw.rs`](crates/tui/src/app/draw.rs) | The part of the screen that changes: the work, the input and the line below it |
| [`app/print.rs`](crates/tui/src/app/print.rs), [`app/entry.rs`](crates/tui/src/app/entry.rs), [`app/printed.rs`](crates/tui/src/app/printed.rs) | What is printed, how it looks folded and open, and what can still change of it |
| [`app/side.rs`](crates/tui/src/app/side.rs) | The talk on the side |
| [`app/standing.rs`](crates/tui/src/app/standing.rs) | The only place where the screen reads the agent |
| [`window.rs`](crates/tui/src/window.rs) | Scrolling, marking and clicking while the program has the mouse |
| [`theme.rs`](crates/tui/src/theme.rs), [`motion.rs`](crates/tui/src/motion.rs) | The colours, and what moves |
| [`commands.rs`](crates/tui/src/commands.rs) | The commands that begin with `/`; those about models and the sandbox are in [`commands/`](crates/tui/src/commands) |

The core knows nothing of the terminal. It says what happens as events and asks the person through questions, so another interface can use it as it is. [`lib.rs`](crates/core/src/lib.rs) names what an interface needs.

To add a provider, implement the `Provider` trait and register it in [`provider.rs`](crates/core/src/provider.rs). API keys and OAuth are both supported. Conversations are stored in the Claude Messages format. For a service that speaks it too, [`deepseek.rs`](crates/core/src/provider/deepseek.rs) is a short example; any other has to convert it, as [`responses.rs`](crates/core/src/provider/responses.rs) does for OpenAI. For a sign-in in the browser, [`chatgpt.rs`](crates/core/src/provider/chatgpt.rs) is the example: the core only asks to open a page, so another interface can do that in its own way. An image is stored only as the path of its file: each provider reads it and sends it the way its service wants it.

## License

[MIT](LICENSE)
