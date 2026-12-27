//! `agent-fleet panes` (#2500): the owner of this machine says whether the hub's board may read
//! its panes, and type into them. Turning either on is a person's: an agent is refused. That
//! stops a mistake and an agent that follows its rules, not one that means to get round it, which
//! can also write `panes.toml` itself. Turning off is open to anyone.

use std::io::{BufRead, Write};

use anyhow::{Result, bail};

use super::ctx::Ctx;
use super::remote_board::{agent_runs_this, person_reads};
use super::{PanesCmd, TypingCmd};
use crate::remote_pane;

pub(crate) fn run(ctx: &Ctx, cmd: &PanesCmd) -> Result<()> {
    let Some(dir) = crate::fleet_config::machine_dir(&ctx.cli.instance) else {
        bail!("this machine has no config folder");
    };
    match cmd {
        PanesCmd::On { token_file } => {
            if agent_runs_this() {
                bail!(
                    "panes on is the person's: an agent does not open this machine's panes to \
                     the board. Run it yourself, in a terminal of your own"
                );
            }
            println!(
                "{} `agent-fleet panes off` ends it.",
                remote_pane::WHO_READS
            );
            remote_pane::turn(&dir, Some(token_file))?;
            println!(
                "on: its running host connects by itself (`agent-fleet doctor` says if it cannot)"
            );
        }
        PanesCmd::Off => {
            remote_pane::turn(&dir, None)?;
            println!("off: the board reads no pane of this machine");
        }
        PanesCmd::Typing { cmd: TypingCmd::On } => {
            if !person_reads() {
                bail!(
                    "panes typing on is the person's: an agent does not open this machine to \
                     typing. Run it yourself, in a terminal of your own"
                );
            }
            print!("{}\nType yes to turn it on: ", remote_pane::TYPING_PRICE);
            std::io::stdout().flush()?;
            let mut said = String::new();
            std::io::stdin().lock().read_line(&mut said)?;
            if said.trim() != "yes" {
                bail!("typing is left as it was");
            }
            remote_pane::turn_typing(&dir, true)?;
            println!("on: a view opened on the board now types there");
        }
        PanesCmd::Typing {
            cmd: TypingCmd::Off,
        } => {
            remote_pane::turn_typing(&dir, false)?;
            println!("off: the board types nothing into this machine's panes");
        }
    }
    Ok(())
}
