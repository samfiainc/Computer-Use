//! Shell completion scripts generated from the command table.

use cu_core::{Error, Result};
use serde_json::json;

use crate::args::{Command, Opt, COMMANDS, GLOBAL_OPTS};
use crate::output::Out;

fn flags<'a>(opts: impl Iterator<Item = &'a Opt> + Clone) -> Vec<String> {
    let mut v: Vec<String> = opts.clone().map(|o| format!("--{}", o.long)).collect();
    v.extend(opts.filter_map(|o| o.short.map(|c| format!("-{c}"))));
    v
}

fn names(c: &Command) -> impl Iterator<Item = &'static str> + '_ {
    std::iter::once(c.name).chain(c.aliases.iter().copied())
}

fn bash() -> String {
    let commands: Vec<&str> = COMMANDS.iter().flat_map(names).collect();
    let mut s = String::from("# bash completion for cu\n_cu() {\n    local cur cmd i\n    cur=\"${COMP_WORDS[COMP_CWORD]}\"\n    cmd=\"\"\n    for ((i = 1; i < COMP_CWORD; i++)); do\n        case \"${COMP_WORDS[i]}\" in\n            -*) ;;\n            *) cmd=\"${COMP_WORDS[i]}\"; break ;;\n        esac\n    done\n");
    s.push_str(&format!("    local globals=\"{}\"\n", flags(GLOBAL_OPTS.iter()).join(" ")));
    s.push_str(&format!(
        "    if [[ -z \"$cmd\" ]]; then\n        COMPREPLY=($(compgen -W \"{} $globals\" -- \"$cur\"))\n        return\n    fi\n    local opts=\"\"\n    case \"$cmd\" in\n",
        commands.join(" ")
    ));
    for c in COMMANDS {
        let mut words = flags(c.all_opts());
        match c.name {
            "completions" => words.extend(["bash", "zsh", "fish"].map(String::from)),
            "daemon" => words
                .extend(["run", "start", "status", "stop", "install-launchd", "uninstall"].map(String::from)),
            "permissions" => words.extend(["status", "request", "open", "explain"].map(String::from)),
            "mcp" => words.extend(
                ["config", "claude-code", "claude-desktop", "codex", "cursor", "vscode"].map(String::from),
            ),
            "policy" => words.extend(["lint", "show", "presets"].map(String::from)),
            "trajectory" => words.extend(["diff", "scrub", "view"].map(String::from)),
            "help" => words.extend(COMMANDS.iter().map(|c| c.name.to_string())),
            _ => {}
        }
        s.push_str(&format!(
            "        {}) opts=\"{}\" ;;\n",
            names(c).collect::<Vec<_>>().join("|"),
            words.join(" ")
        ));
    }
    s.push_str("    esac\n    COMPREPLY=($(compgen -W \"$opts $globals\" -- \"$cur\"))\n    if [[ ${#COMPREPLY[@]} -eq 0 ]]; then\n        COMPREPLY=($(compgen -f -- \"$cur\"))\n    fi\n}\ncomplete -F _cu cu\n");
    s
}

fn zsh_escape(s: &str) -> String {
    s.replace('\'', "'\\''").replace(':', "\\:").replace('[', "\\[").replace(']', "\\]")
}

fn zsh() -> String {
    let mut s = String::from(
        "#compdef cu\n# zsh completion for cu\n_cu() {\n    local -a commands globals\n    commands=(\n",
    );
    for c in COMMANDS {
        s.push_str(&format!("        '{}:{}'\n", c.name, zsh_escape(c.summary)));
    }
    s.push_str("    )\n    globals=(\n");
    for o in GLOBAL_OPTS {
        s.push_str(&format!("        '--{}[{}]'\n", o.long, zsh_escape(o.help)));
    }
    s.push_str("    )\n    if (( CURRENT == 2 )); then\n        _describe -t commands 'cu command' commands\n        return\n    fi\n    case ${words[2]} in\n");
    for c in COMMANDS {
        let specs: Vec<String> = c
            .all_opts()
            .map(|o| {
                let value = if o.value.is_some() { ":value:_files" } else { "" };
                format!("'--{}[{}]{}'", o.long, zsh_escape(o.help), value)
            })
            .collect();
        s.push_str(&format!(
            "        {}) _arguments $globals {} '*:arg:_files' ;;\n",
            names(c).collect::<Vec<_>>().join("|"),
            specs.join(" ")
        ));
    }
    s.push_str("    esac\n}\ncompdef _cu cu\n");
    s
}

fn fish_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\'', "\\'")
}

fn fish() -> String {
    let mut s = String::from("# fish completion for cu\ncomplete -c cu -f\n");
    for o in GLOBAL_OPTS {
        let short = o.short.map(|c| format!(" -s {c}")).unwrap_or_default();
        let req = if o.value.is_some() { " -r" } else { "" };
        s.push_str(&format!("complete -c cu -l {}{short}{req} -d '{}'\n", o.long, fish_escape(o.help)));
    }
    for c in COMMANDS {
        s.push_str(&format!(
            "complete -c cu -n __fish_use_subcommand -a {} -d '{}'\n",
            c.name,
            fish_escape(c.summary)
        ));
        for o in c.all_opts() {
            let short = o.short.map(|ch| format!(" -s {ch}")).unwrap_or_default();
            let req = if o.value.is_some() { " -r" } else { "" };
            s.push_str(&format!(
                "complete -c cu -n '__fish_seen_subcommand_from {}' -l {}{short}{req} -d '{}'\n",
                names(c).collect::<Vec<_>>().join(" "),
                o.long,
                fish_escape(o.help)
            ));
        }
    }
    s
}

pub fn completions(shell: &str) -> Result<Out> {
    let script = match shell {
        "bash" => bash(),
        "zsh" => zsh(),
        "fish" => fish(),
        other => return Err(Error::InvalidArgument(format!("unknown shell {other:?} (bash, zsh, fish)"))),
    };
    Ok(Out::new(json!({ "shell": shell, "script": script }), script.trim_end().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_mention_every_command() {
        for shell in ["bash", "zsh", "fish"] {
            let out = completions(shell).unwrap().text;
            for c in COMMANDS {
                assert!(out.contains(c.name), "{shell} misses {}", c.name);
            }
            assert!(out.contains("json"));
        }
        assert!(completions("tcsh").is_err());
    }
}
