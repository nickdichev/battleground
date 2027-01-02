//! `bgr card`.

use anyhow::{Context as _, Result, bail};
use battleground_hcclient::Machine;
use battleground_state::{self as state, CardChange, CardRef, NewCard};
use serde_json::{Value, json};

use crate::args::color_of;
use crate::cmd::CardCmd;
use crate::ctx::{self, Ctx, block};
use crate::out::{self, print_json};

pub(super) fn card_cmd(c: &Ctx, cmd: CardCmd) -> Result<()> {
    let card = |n: u64| CardRef { machine: c.machine.clone(), n };
    match cmd {
        CardCmd::Add { text, color, on, free } => {
            let me = ctx::me();
            let (machine, pin) = match (on, free) {
                (_, true) => (c.machine.clone(), None),
                (Some(t), _) => {
                    let a = c.resolve(&t)?;
                    (a.machine.clone(), Some(a))
                }
                (None, false) => match me.clone().filter(|_| c.machine.is_local()) {
                    Some(m) => (Machine::Local, Some(m)),
                    None => (c.machine.clone(), None),
                },
            };
            let author = me.filter(|_| machine.is_local()).map(|m| m.id);
            let new = NewCard { text, color: color_of(&color)?.into(), author, pin: pin.map(|p| (p.id, 0.0, -180.0)), ..NewCard::default() };
            let r = block(c.state.add_card(&machine, new))?;
            print_json(&json!({"id": r.n}));
            Ok(())
        }
        CardCmd::List { all } => {
            let cards = block(c.state.cards(&c.machine, all))?;
            print_json(&Value::Array(cards.iter().map(out::card_json).collect()));
            Ok(())
        }
        CardCmd::Check { id, item, undo } => {
            let cards = block(c.state.cards(&c.machine, true))?;
            let cv = cards.iter().find(|x| x.data.n == id).with_context(|| format!("no card {id}"))?;
            let (text, k) = item.checked_sub(1).and_then(|i| state::ops::item_ref(&cv.data.text, i)).with_context(|| format!("card {id} has no item {item}"))?;
            Ok(block(c.state.update_card(&card(id), CardChange::Tick { text, k, done: !undo }))?)
        }
        CardCmd::AddItem { id, text } => {
            let text = text.trim().to_string();
            if text.is_empty() {
                bail!("an item needs text");
            }
            Ok(block(c.state.update_card(&card(id), CardChange::AddItem { text, token: state::keys::new_token() }))?)
        }
        CardCmd::Archive { id } => Ok(block(c.state.update_card(&card(id), CardChange::Archived(true)))?),
        CardCmd::Restore { id } => Ok(block(c.state.update_card(&card(id), CardChange::Archived(false)))?),
        CardCmd::Rm { id } => {
            let cards = block(c.state.cards(&c.machine, true))?;
            if !cards.iter().any(|x| x.data.n == id) {
                bail!("no card {id}");
            }
            Ok(block(c.state.remove_card(&card(id)))?)
        }
    }
}
