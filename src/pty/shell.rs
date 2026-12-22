use anyhow::Result;
use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};
use std::env;
use std::fs;
use std::io::{self, Write};
use std::sync::mpsc::{channel, Sender};
use std::thread;

pub struct PtyProcess {
    pub writer: Box<dyn Write + Send>,
    pub master: Box<dyn MasterPty + Send>,
}

// zsh reads $ZDOTDIR/.zshenv and .zshrc; we point ZDOTDIR at these shims, restore the user's
// dotfiles unchanged, then add OSC 133 marks (A prompt, B input, C exec, D;code done) for blocks,
// OSC 7 (cwd, for new tabs) and OSC 633;E (command line, for block copy/rerun).
// Control chars are blanked in the command so it can't terminate or nest the OSC.
const ZSHENV: &str = r#"_kterm_zd=$ZDOTDIR
ZDOTDIR=${KTERM_USER_ZDOTDIR:-$HOME}
[[ -r $ZDOTDIR/.zshenv ]] && source $ZDOTDIR/.zshenv
KTERM_USER_ZDOTDIR=$ZDOTDIR
ZDOTDIR=$_kterm_zd
unset _kterm_zd
"#;

const ZSHRC: &str = r#"ZDOTDIR=$KTERM_USER_ZDOTDIR
unset KTERM_USER_ZDOTDIR
[[ -r $ZDOTDIR/.zshrc ]] && source $ZDOTDIR/.zshrc
_kterm_precmd() {
  local s=$?
  print -n "\e]133;D;$s\a\e]7;file://$HOST$PWD\a\e]133;A\a"
  # Themes rebuild PS1 every prompt, so re-append the input mark when it is missing.
  [[ $PS1 == *'133;B'* ]] || PS1+=$'%{\e]133;B\a%}'
}
_kterm_preexec() { print -rn -- $'\e]133;C\a\e]633;E;'"${1//[[:cntrl:]]/ }"$'\a' }
autoload -Uz add-zsh-hook
add-zsh-hook precmd _kterm_precmd
add-zsh-hook preexec _kterm_preexec
"#;

// bash: --rcfile replaces ~/.bashrc, so source it ourselves. The status hook runs first to see
// the real $?; the B mark is re-added last because prompt tools (starship...) rebuild PS1.
const BASHRC: &str = r#"[[ -r ~/.bashrc ]] && source ~/.bashrc
_kterm_pre() { local s=$?; printf '\e]133;D;%s\a\e]7;file://%s%s\a\e]133;A\a' "$s" "$HOSTNAME" "$PWD"; return $s; }
# PS0 is expanded right before a command runs; `history 1` is that command ("  42  cmd").
_kterm_exec() { local c; c=$(HISTTIMEFORMAT= builtin history 1); c=${c#*[0-9]  }; printf '\e]133;C\a\e]633;E;%s\a' "${c//[[:cntrl:]]/ }"; }
_kterm_post() { local s=$?; [[ $PS1 == *'133;B'* ]] || PS1+='\[\e]133;B\a\]'; return $s; }
if (( BASH_VERSINFO[0] > 5 || (BASH_VERSINFO[0] == 5 && BASH_VERSINFO[1] >= 1) )); then
  PROMPT_COMMAND=(_kterm_pre "${PROMPT_COMMAND[@]}" _kterm_post)
else
  PROMPT_COMMAND="_kterm_pre;${PROMPT_COMMAND:+$PROMPT_COMMAND;}_kterm_post"
fi
PS0+='$(_kterm_exec)'
"#;

// fish >= 4 emits OSC 133 natively; these handlers cover older versions (duplicates are harmless).
const FISH_INIT: &str = r#"function __kterm_post --on-event fish_postexec; printf '\e]133;D;%s\a' $status; end
function __kterm_prompt --on-event fish_prompt; printf '\e]7;file://%s%s\a\e]133;A\a' $hostname $PWD; end
function __kterm_exec --on-event fish_preexec; printf '\e]133;C\a\e]633;E;%s\a' (string replace -ra '[[:cntrl:]]' ' ' -- $argv[1]); end"#;

fn integration_dir() -> Option<std::path::PathBuf> {
    let dir = dirs::cache_dir()?.join("kterm");
    fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

fn setup_bash_integration(cmd: &mut CommandBuilder) -> Option<()> {
    let rc = integration_dir()?.join("bashrc");
    fs::write(&rc, BASHRC).ok()?;
    cmd.arg("--rcfile");
    cmd.arg(rc);
    Some(())
}

fn setup_zsh_integration(cmd: &mut CommandBuilder) -> Option<()> {
    let dir = integration_dir()?.join("zsh");
    fs::create_dir_all(&dir).ok()?;
    fs::write(dir.join(".zshenv"), ZSHENV).ok()?;
    fs::write(dir.join(".zshrc"), ZSHRC).ok()?;
    if let Ok(user) = env::var("ZDOTDIR") {
        cmd.env("KTERM_USER_ZDOTDIR", user);
    }
    cmd.env("ZDOTDIR", dir);
    Some(())
}

/// `size` carries pixels too: image tools read them from TIOCGWINSZ as soon as they start.
pub fn spawn_interactive_shell(size: PtySize, cwd: Option<&str>) -> Result<PtyProcess> {
    let pty_system = native_pty_system();

    let pty_pair = pty_system.openpty(size)?;

    let shell_path = env::var("SHELL").unwrap_or_else(|_| "/bin/bash".to_string());

    let mut cmd = CommandBuilder::new(&shell_path);
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    cmd.env("TERM_PROGRAM", "kterm");
    if let Some(dir) = cwd.filter(|d| std::path::Path::new(d).is_dir()) {
        cmd.cwd(dir);
    }
    let integrated = match shell_path.rsplit('/').next().unwrap_or_default() {
        "zsh" => setup_zsh_integration(&mut cmd),
        "bash" => setup_bash_integration(&mut cmd),
        "fish" => {
            cmd.arg("-C");
            cmd.arg(FISH_INIT);
            Some(())
        }
        _ => None,
    };
    if integrated.is_none() {
        eprintln!("kterm: no shell integration for {shell_path}, blocks disabled");
    }
    let mut child = pty_pair.slave.spawn_command(cmd)?;
    // Reaped here so every closed tab's shell doesn't stay behind as a zombie.
    thread::spawn(move || child.wait());

    drop(pty_pair.slave);
    let mut pty_writer = pty_pair.master.take_writer()?;

    // Writes happen off the UI thread: a big paste can fill the PTY while the shell is blocked
    // echoing into our (back-pressured) reader, which would otherwise deadlock the UI.
    let (tx, rx) = channel::<Vec<u8>>();
    thread::spawn(move || {
        for chunk in rx {
            if pty_writer.write_all(&chunk).and_then(|_| pty_writer.flush()).is_err() {
                break;
            }
        }
    });

    Ok(PtyProcess {
        writer: Box::new(ChannelWriter(tx)),
        master: pty_pair.master,
    })
}

struct ChannelWriter(Sender<Vec<u8>>);

impl Write for ChannelWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.send(buf.to_vec()).map_err(|_| io::ErrorKind::BrokenPipe)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
