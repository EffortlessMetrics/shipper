# Install shell completions

Run `shipper completion <shell>` from any directory. It writes a script
for the `shipper` command to stdout, including with `--quiet` or
`--format json`. It needs no Cargo workspace and changes no shell settings.

Use a new file in an empty directory. Check the exit status and review the
file before loading it. A closed pipe or full disk can leave a partial file.
On a write error Shipper exits with code 1 and reports the error on stderr.
Keep your working completion until the replacement is ready.

Choose the section for your shell. After loading the script, type
`shipper ci az` and press **Tab**. Expect `azure-devops`. Regenerate the
script after upgrading Shipper to pick up new commands and flags.

## Bash

```bash
shipper completion bash > shipper.bash && bash -n shipper.bash
```

After both commands succeed, run `source ./shipper.bash` for this session.
With bash-completion installed, save the reviewed script as
`~/.local/share/bash-completion/completions/shipper` for future sessions.
If you set `XDG_DATA_HOME`, use its `bash-completion/completions` directory.

## Zsh

```zsh
shipper completion zsh > _shipper && zsh -n _shipper
```

Put the reviewed `_shipper` in a user-owned directory such as `~/.zfunc`.
Create it first if needed. In `~/.zshrc`, add the directory to `fpath`
**before** your existing `compinit` call. If you already initialize
completion, only the first line is needed.

```zsh
fpath=("$HOME/.zfunc" $fpath)
autoload -Uz compinit
compinit
```

Open a new Zsh session.

## Fish

```fish
shipper completion fish > shipper.fish
and fish -n shipper.fish
```

Run `source ./shipper.fish` after a successful check. For automatic loading,
put the reviewed file in `$__fish_config_dir/completions/shipper.fish`,
usually `~/.config/fish/completions/shipper.fish`.

## PowerShell 7

```powershell
$script = shipper completion powershell
if ($LASTEXITCODE -ne 0) { throw "Completion generation failed" }
$script | Set-Content -Encoding utf8 ./shipper.ps1
```

After reviewing the file, run `. ./shipper.ps1` to register the completer
for this session. To load it at startup, save it at a stable path and
dot-source that path from `$PROFILE`.

## Elvish

```elvish
shipper completion elvish > shipper.elv
```

The completer uses the interactive editor. Add the reviewed contents to
your interactive `rc.elv`, usually `~/.config/elvish/rc.elv`, and start
a new Elvish session. Running the file as a standalone script can fail
because the editor is unavailable there.
