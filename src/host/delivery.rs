//! Tell delivery on the host: the delivery loop and each tell's ring, the rings kept across a
//! restart (`unseen-rings.json`), the pane mailbox and `hook mail`, and the doorbell text.

use super::*;
use crate::mux::Question;
use crate::state::Msg;
use crate::stuck::InBox;

mod held;
mod seat;

use held::Draft;

/// How long a ring waits for its program's `prompt` (`Host::took_turn`): the hook posts to the
/// hub and the replica follows it.
const PROMPT_WAIT: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 20 });

/// A failed ring is retried at most this often.
const RETRY_AFTER: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 60 });
/// How long a digest written here may be missing from the fold. The host folds what it wrote at
/// its next pass, so one still missing never comes: the hub refused the same event before, and
/// that is final (`store::Standing::Refused`).
const HANDED_WAIT: Duration = RETRY_AFTER;
/// The delivery loop looks at least this often.
const PASS: Duration = Duration::from_secs(10);
/// How long past its window a tell may be held for the coordinator's digest: one pass.
const DIGEST_GRACE: Duration = if cfg!(test) {
    Duration::from_millis(100)
} else {
    PASS
};
/// How often a letter this host does not fold is written again (`Letters`).
const LETTER_AGAIN: Duration = Duration::from_secs(60 * 60);
/// A ring held by a dialog or an unreadable screen this long alerts the recipient's lead (#832).
const HELD_ALERT: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 10 * 60 });
/// How long a ring waits for herdr to show the agent `working` again. A test that expects none
/// sits it out; one that expects it is woken by the event.
const SAW_WORKING: Duration = Duration::from_secs(20);
// A test that sits this wait out shortens it, for its own thread only: every other test waits
// as the product does, so a slow machine misses no answer (#1563).
#[cfg(test)]
thread_local!(pub(crate) static SHORT_SAW_WORKING: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) });
fn saw_working_wait() -> Duration {
    #[cfg(test)]
    if let Some(short) = SHORT_SAW_WORKING.get() {
        return short;
    }
    SAW_WORKING
}
/// How long after a queued ring the host waits before it looks for the text on the screen.
const QUEUE_CHECK_SHIPPED: Duration = Duration::from_secs(2);
const QUEUE_CHECK: Duration = if cfg!(test) {
    Duration::from_millis(500)
} else {
    QUEUE_CHECK_SHIPPED
};

impl Host {
    /// Rings doorbells for this host's agents. `msg.delivered` is written only after this host
    /// has itself logged the agent turning `working` after the prompt; herdr accepting the prompt
    /// proves nothing. The exception is a busy claude agent, which queues the input: that ring is
    /// logged on submission.
    pub(super) async fn delivery_loop(self: Arc<Self>) {
        // Where each tell's ring is (`tell::Delivery`), and the counters beside it.
        let mut rings: HashMap<String, Ring> = load_unseen(&self.cfg.data_dir);
        let mut saved = Vec::new();
        let mut digest_cfg_warned = false;
        let mut letters = Letters::default();
        // When a digest was last written, or a tell held too long for one was let go.
        let mut digest_woke: Option<Instant> = None;
        // Recipients whose input box holds what a person may have typed.
        let mut drafts: HashMap<String, Draft> = HashMap::new();
        // When each card about a held box of this host was last looked at.
        let mut cards: HashMap<String, Instant> = HashMap::new();
        // No mail survives from a previous run (`Mailed` is not persisted): a doorbell a previous run left would never be taken back, and
        // could reach the pane's next agent or one already read. Pending tells are posted anew.
        let root = self.paths().mail_root();
        if let Err(err) = std::fs::remove_dir_all(&root)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("agent-fleet host: clearing {}: {err}", root.display());
        }
        loop {
            tokio::select! {
                _ = self.wake.notified() => {}
                _ = tokio::time::sleep(PASS) => {}
            }
            let view = match self.view() {
                Ok(view) => {
                    for (old, new) in &view.state.renamed {
                        rings.values_mut().for_each(|r| r.state.renamed(old, new));
                    }
                    view
                }
                Err(err) => {
                    eprintln!("agent-fleet host: replica: {err}");
                    continue;
                }
            };
            let now = chrono::Utc::now();
            self.withdraw_box_cards(&view.state, &mut cards).await;
            // Recipients whose ring drew no `prompt` this pass: their further rings are not
            // waited on again, so one wedged pane holds the loop `PROMPT_WAIT` once per pass.
            let mut no_turn: HashSet<String> = HashSet::new();
            // Expired, or its recipient gone: handed to the coordinator, never rung. The dead
            // letter's id comes from the tell's, so a retry or a second writer is the same event.
            let dead = view.state.dead_letters(&self.cfg.host, now);
            for (id, letter) in &dead {
                let mut e = self.presence(Known::MsgSent(letter.clone())).re(id);
                e.id = dead_letter_id(std::slice::from_ref(id));
                if self.publish_letter(&mut letters, e).await {
                    eprintln!(
                        "agent-fleet host: {id} handed to {}: {}, {}",
                        letter.to,
                        letter.kind,
                        crate::cmdline::unlogged(&letter.text)
                    );
                }
            }
            // #456: a quiet tell that is dead anyway — expired, its recipient or its task gone —
            // is not worth the root's attention: closed unrung through the same `msg.delivered`
            // shape a stale unrung report uses, one log line a drop.
            for (id, to) in view.state.quiet_drops(&self.cfg.host, now) {
                let mut e = self
                    .presence(Known::MsgDelivered(MsgDelivered {
                        to: to.clone(),
                        observed: AgentState::Done,
                        rung: None,
                        attempts: Some(0),
                        ack: false,
                        session: None,
                        taken: false,
                    }))
                    .re(&id);
                e.id = dead_letter_id(&[id.clone(), "drop-quiet".into()]);
                if self.publish_letter(&mut letters, e).await {
                    eprintln!("agent-fleet host: {id} to {to}: quiet, tell dropped");
                }
            }
            // Status reports that waited out a reconnect: one digest per pass, never one each.
            if let Some((ids, digest)) = view.state.report_digest(&self.cfg.host, now) {
                let mut e = self.presence(Known::MsgSent(digest));
                e.id = dead_letter_id(&ids);
                if self.publish_letter(&mut letters, e).await {
                    eprintln!(
                        "agent-fleet host: {} stale reports handed to the coordinator in one digest",
                        ids.len()
                    );
                }
            }
            let dead: HashSet<&String> = dead.iter().map(|(id, _)| id).collect();
            let (pending, unread) = (view.state.msgs(), view.state.unread());
            let live = |id: &String| view.state.mail.get(id).is_some_and(Mail::queued);
            rings.retain(|id, r| {
                if !live(id)
                    && let Delivery::Mailed { file, .. } = &r.state
                    && let Err(err) = std::fs::remove_file(file)
                    && err.kind() != std::io::ErrorKind::NotFound
                {
                    eprintln!("agent-fleet host: {id}: mailbox: {err}");
                }
                live(id)
            });
            self.save_unseen(&rings, &mut saved);
            // Relayed tells to the coordinator are one digest per window, never one ring each.
            // One that is dead, or in a digest written but not yet folded, goes in no second
            // one and holds back no other (#2972).
            for (id, ring) in &mut rings {
                if matches!(ring.state, Delivery::Handed { at } if at.elapsed() >= HANDED_WAIT)
                    && ring.apply(id, Move::Lapse)
                {
                    ring.alone = true;
                    eprintln!(
                        "agent-fleet host: {id}: its digest is not in the log this host follows; it rings as itself"
                    );
                }
            }
            let digest_sec = match self
                .cfg
                .config_dir
                .as_deref()
                .map(crate::fleet_config::tell_digest_sec)
            {
                None => crate::fleet_config::DEFAULT_TELL_DIGEST_SEC,
                Some(Ok(sec)) => sec,
                Some(Err(err)) => {
                    if !digest_cfg_warned {
                        eprintln!("agent-fleet host: [tells] digest_sec: {err:#}; using default");
                        digest_cfg_warned = true;
                    }
                    crate::fleet_config::DEFAULT_TELL_DIGEST_SEC
                }
            };
            let mut digest_plan = view.state.tell_digest(
                &self.cfg.host,
                now,
                chrono::Duration::seconds(digest_sec as i64),
                &|id| {
                    self.late_muted(id)
                        || dead.iter().any(|d| *d == id)
                        || rings
                            .get(id)
                            .is_some_and(|r| r.alone || matches!(r.state, Delivery::Handed { .. }))
                },
            );
            let mut unwritten = None;
            if let Some((ids, digest)) = digest_plan.digest.clone() {
                let mut e = self.presence(Known::MsgSent(digest));
                e.id = dead_letter_id(&ids);
                unwritten = Some(e.id.clone());
                let outcome = self.publish_outcome(e).await;
                // A set the hub does not take is refused at the next pass too.
                if let crate::host::PublishOutcome::Refused(_) = outcome {
                    for id in &ids {
                        rings.entry(id.clone()).or_default().alone = true;
                    }
                    self.wake.notify_one();
                }
                if let crate::host::PublishOutcome::Written { .. } = outcome {
                    for id in &ids {
                        let ring = rings.entry(id.clone()).or_default();
                        // Its doorbell leaves the mailbox: the digest stands for it now.
                        if let Delivery::Mailed { file, .. } = &ring.state
                            && let Err(err) = std::fs::remove_file(file)
                            && err.kind() != std::io::ErrorKind::NotFound
                        {
                            eprintln!("agent-fleet host: {id}: mailbox: {err}");
                        }
                        ring.apply(id, Move::Hand(Instant::now()));
                    }
                    digest_woke = Some(Instant::now());
                    eprintln!(
                        "agent-fleet host: {} relayed tells batched for the coordinator in one digest",
                        ids.len()
                    );
                    self.wake.notify_one();
                }
            }
            // Whatever keeps the digest away, a tell waits its window and one pass, counted from
            // when this host first held it: no date in the log lengthens that (#2972). The
            // oldest rings as itself; its `read` brings the others, so the next one rings only
            // a window later.
            for (id, ring) in &mut rings {
                if !digest_plan.held.contains(id) {
                    ring.held_for_digest = None;
                }
            }
            // One time for the pass: of those first held together the oldest by date rings.
            let looked = Instant::now();
            for id in &digest_plan.held {
                let ring = rings.entry(id.clone()).or_default();
                ring.held_for_digest.get_or_insert(looked);
            }
            let longest = Duration::from_secs(digest_sec).saturating_add(DIGEST_GRACE);
            let over = |at: Instant| window_over(at, looked, longest);
            if digest_woke.is_none_or(over)
                && let Some(id) = oldest_over(
                    digest_plan.held.iter().filter_map(|id| {
                        let ring = rings.get(id)?;
                        let handed = matches!(ring.state, Delivery::Handed { .. });
                        let held = ring.held_for_digest.filter(|_| !handed)?;
                        Some((held, view.state.mail[id].msg.since, id.clone()))
                    }),
                    looked,
                    longest,
                )
                && let Some(ring) = rings.get_mut(&id)
            {
                eprintln!(
                    "agent-fleet host: {id}: no digest within {}: {}; it rings as itself",
                    window_text(digest_sec),
                    no_digest_why(digest_plan.window_from.as_ref(), unwritten.as_deref())
                );
                ring.alone = true;
                digest_plan.held.remove(&id);
                digest_woke = Some(Instant::now());
            }
            let held_why = |ring: &Ring| {
                if ring.held_for_digest.is_some_and(over) {
                    return "no digest came within its window: another tell rang, and its read brings this one".into();
                }
                let window = window_text(digest_sec);
                format!("it goes in the coordinator's next digest, within {window}")
            };
            // Unread 10 min by an idle, blocked or hung agent: its sender is told once, in one
            // letter per recipient; the tells stay queued. After the digest's plan: a host that
            // has just started has said no reason yet, and knows this one (#2972).
            let quiet = crate::fleet_config::tells_quiet(self.cfg.config_dir.as_deref());
            let untried = |id: &str| {
                let ring = rings.get(id)?;
                let held = digest_plan.held.contains(id) && ring.is_untried();
                held.then(|| held_why(ring)).or_else(|| ring.untried())
            };
            for (id, letter) in view.state.escalations(&self.cfg.host, now, quiet, &untried) {
                let mut ids = vec![id.clone()];
                ids.extend(letter.closes.iter().cloned());
                let n = ids.len();
                ids.push(crate::state::UNREAD.into());
                let mut e = self.presence(Known::MsgSent(letter)).re(&id);
                e.id = dead_letter_id(&ids);
                if self.publish_letter(&mut letters, e).await {
                    eprintln!(
                        "agent-fleet host: {n} tell(s) from {id} on unread by an idle, blocked or hung agent; its sender told"
                    );
                }
            }
            // The cards that wait on the person go into the coordinator's conversation when
            // that is a T3 Code chat (#2173). With a terminal the person has the board.
            let root = view.state.coordinator().filter(|c| self.mine(c));
            let in_a_chat = matches!(self.cfg.mux.agents(), crate::mux::Mux::T3Code(_))
                || root.is_some_and(|c| {
                    let panes = self.panes.read();
                    panes
                        .agents()
                        .any(|(p, l)| p == crate::mux::SEAT_PANE && l.agent == *c)
                });
            if in_a_chat
                && let Some(life) = root.and_then(|c| view.state.agents.get(c))
                && let Some(plain) = view.state.card_tell(now, "")
                && let Some(tell) = view
                    .state
                    .card_tell(now, &format!("END_{}", ulid::Ulid::new()))
            {
                // The same cards to the same session in one hour are one event; the hour lets
                // cards whose tell died be written again. The end mark is new each time.
                let hour = (now.timestamp() / 3600).to_string();
                let ids = [plain.text, life.life.clone(), hour];
                let mut e = self.presence(Known::MsgSent(tell));
                e.id = dead_letter_id(&ids);
                if self.publish(e).await {
                    self.wake.notify_one();
                }
            }
            // The tells of this host's agents that are unread and never rung again say why.
            for (id, u) in &unread {
                let Some(to) = view.state.recipient(&u.msg.to).filter(|to| self.mine(to)) else {
                    continue;
                };
                let why = if u.rings >= u.msg.max_rings() {
                    format!("rung {} times and not read: not rung again", u.rings)
                } else if view.state.merge_already_said(u.msg) {
                    "merge.done already says it".to_string()
                } else if view.state.stopped_on_account(to) {
                    "it is stopped on its account".to_string()
                } else {
                    continue;
                };
                hold(&mut rings, id, to, why);
            }
            // The tells for each chat this pass: they go as one line.
            let mut for_chat: std::collections::BTreeMap<String, Vec<seat::Due>> = BTreeMap::new();
            // Recipients a ring was typed to this pass: one is enough to make them read.
            let mut woke: HashSet<String> = HashSet::new();
            // Delivered and not read (`msg.read`) once its backoff is up: rung again, like a first
            // ring, except that its old ring on the screen proves nothing. An expired one rests.
            let due = unread
                .iter()
                .filter(|(id, u)| {
                    u.rings < u.msg.max_rings()
                        // 0: its present recipient has had none.
                        && (u.rings == 0 || now - u.delivered >= retransmit_after(u.rings))
                        && !u.msg.expired(now)
                        // Its ring ended at a prompt of its program twice over, with nothing
                        // done in between: not again until it gets past one (#2891).
                        && !view
                            .state
                            .recipient(&u.msg.to)
                            .is_some_and(|to| view.state.rung_out(to, id))
                        // A MERGED rung before its merge.done says nothing new since (#456).
                        && !view.state.merge_already_said(u.msg)
                        // Stopped on its account, it cannot read: typing again only fails
                        // again (#460). Its tells ring once it works.
                        && view
                            .state
                            .recipient(&u.msg.to)
                            .is_none_or(|to| !view.state.stopped_on_account(to))
                })
                .map(|(id, u)| (id, u.msg, (u.rings > 0).then_some(u.rings)));
            for (id, msg, cycle) in pending.iter().map(|(id, m)| (id, *m, None)).chain(due) {
                let again = cycle.is_some();
                // Handed to the coordinator, or dropped, above: each says so there.
                if dead.contains(id) || msg.expired(now) {
                    continue;
                }
                // Resolved per pass: a message to `coordinator` follows the role to its holder now.
                let Some(to) = view.state.recipient(&msg.to) else {
                    hold(&mut rings, id, &msg.to, "nobody holds that role");
                    continue;
                };
                let mine = self.mine(to);
                // Says why this host's ring waits; another host's tell is not this one's to say.
                let skip = |rings: &mut HashMap<String, Ring>, why: &str| {
                    if mine {
                        hold(rings, id, to, why);
                    }
                };
                if digest_plan.held.contains(id) {
                    let why = held_why(rings.entry(id.clone()).or_default());
                    skip(&mut rings, &why);
                    continue;
                }
                if self.late_muted(id) {
                    skip(
                        &mut rings,
                        "it came back late, and its tells are read, answered or of a sender that is gone",
                    );
                    continue;
                }
                // One that waited for a digest in vain has waited enough.
                let alone = rings.get(id).is_some_and(|r| r.alone);
                if !again && quiet && !alone && view.state.held_quiet(id, now) {
                    skip(&mut rings, "a quiet tell, it rings with others");
                    continue;
                }
                // A host's status line waits for the recipient's next `read` (`Msg::silent`);
                // the ones that ring do so once (`Msg::rings_at_rest`).
                if msg.silent() && (again || !msg.rings_at_rest()) {
                    skip(
                        &mut rings,
                        "a status line, it waits for the recipient's read",
                    );
                    continue;
                }
                // A digest whose batched tells all moved on — read, as their acks written
                // before the window closed land after it — stands for nothing: it never
                // rings, first time or again (#456).
                if view.state.digest_spent(id) {
                    skip(&mut rings, "its digest stands for nothing anymore");
                    continue;
                }
                // Its successor is about to take the name: the tell waits for that one (#1356).
                if view.state.rings_held(to, now) {
                    skip(&mut rings, "its successor is about to take the name");
                    continue;
                }
                // A pane outside the fleet tree is rung for its tell once, never again
                // on the fleet's own initiative.
                if again && view.state.outside_tree(to) {
                    skip(&mut rings, "outside the fleet tree, it is rung once");
                    continue;
                }
                // A status report that waited out a reconnect went in this pass's digest.
                if msg.stale(now).is_some() && pending.contains_key(id) {
                    continue;
                }
                let target = {
                    let panes = self.panes.read();
                    panes
                        .agents()
                        .find(|(_, l)| l.agent == to)
                        .map(|(p, l)| (p.clone(), l.state, l.working, l.name.clone()))
                };
                // This host has not followed a succession yet: that pane is the earlier session's.
                if target
                    .as_ref()
                    .is_some_and(|(pane, ..)| view.state.earlier_pane(to, pane))
                {
                    skip(
                        &mut rings,
                        "this host still has the pane of its earlier session",
                    );
                    continue;
                }
                // A restart's pane takes no doorbell: it rings once the agent is back.
                if target
                    .as_ref()
                    .is_some_and(|(pane, ..)| self.restart_holds(pane))
                {
                    skip(&mut rings, "a restart holds its pane");
                    continue;
                }
                // It stays pending, with no try counted, and rings on a later pass (#2714).
                if target
                    .as_ref()
                    .is_some_and(|(pane, ..)| self.being_briefed(pane))
                {
                    skip(&mut rings, "it is being briefed");
                    continue;
                }
                // Its files are here before the text that names them is typed; while they are
                // on their way, the other tells ring.
                let text = match &target {
                    Some(_) => match self.brought(&msg.text) {
                        Some(text) => text,
                        None => {
                            skip(&mut rings, "its files are still on their way");
                            continue;
                        }
                    },
                    None => String::new(),
                };
                let key = self.key_of(to);
                let ring = rings.entry(id.clone()).or_default();
                // A busy agent that cannot take typed input finds its doorbell in its pane's
                // mailbox, which `hook mail` hands it at its next tool call: taken (gone from
                // there) is the delivery. Not taken while the agent is working in that pane, it
                // is taken back and rung as usual.
                let mailbox = target
                    .as_ref()
                    // A chat has no hook that takes mail.
                    .filter(|(pane, state, ..)| {
                        !self.cfg.mux.is_chat(pane)
                            && *state == AgentState::Working
                            && !crate::state::queues_input(
                                view.state.agents.get(to).and_then(|a| a.kind.as_deref()),
                            )
                    })
                    // Keyed by herdr's name, as `hook mail` reads it: herdr may call the pane
                    // otherwise than the fleet does (#760).
                    .map(|(pane, _, _, name)| {
                        let name = name.as_deref().unwrap_or(pane);
                        self.paths().mailbox(pane, name).join(id)
                    });
                // A doorbell mailed to an older attempt is withdrawn: whoever took it, it was
                // not this recipient.
                if let Delivery::Mailed {
                    key: k,
                    cycle: c,
                    file,
                    ..
                } = &ring.state
                    && (!k.same(&key) || *c != cycle)
                    && let Err(err) = std::fs::remove_file(file)
                    && err.kind() != std::io::ErrorKind::NotFound
                {
                    eprintln!("agent-fleet host: {id}: mailbox: {err}");
                }
                ring.apply(
                    id,
                    Move::Aim {
                        key: key.clone(),
                        cycle,
                    },
                );
                // #456: a MERGED to the root that `merge.done` already said is closed unrung.
                if !again && ring.state == Delivery::Pending && view.state.merge_already_said(msg) {
                    let delivered = MsgDelivered {
                        to: to.to_string(),
                        observed: target.as_ref().map_or(AgentState::Idle, |t| t.1),
                        rung: None,
                        attempts: Some(0),
                        ack: false,
                        session: None,
                        taken: false,
                    };
                    let how = format!(
                        "{} to {}, closed unrung: merge.done says it",
                        how(cycle),
                        msg.to
                    );
                    self.deliver(ring, id, key, cycle, delivered, &how).await;
                    continue;
                }
                if let Delivery::Mailed { file, at, .. } = ring.state.clone() {
                    let waits = mailbox.as_ref() == Some(&file);
                    // Only NotFound is a take: any other error (an unreadable dir) proves nothing.
                    let res = if waits {
                        file.try_exists().map(|there| !there)
                    } else {
                        match std::fs::remove_file(&file) {
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
                            r => r.map(|()| false),
                        }
                    };
                    let taken = res.unwrap_or_else(|err| {
                        eprintln!("agent-fleet host: {id}: mailbox: {err}; will retry");
                        false
                    });
                    if taken {
                        let delivered = MsgDelivered {
                            to: to.to_string(),
                            observed: AgentState::Working,
                            rung: Some(at),
                            attempts: Some(ring.attempts),
                            ack: true,
                            session: None,
                            // The mailbox file was read at a tool call: the text is in context.
                            taken: true,
                        };
                        self.recovered(Counted::Ring, crate::host::short(to));
                        let how = format!("{} to {} at a tool call", how(cycle), msg.to);
                        self.deliver(ring, id, key, cycle, delivered, &how).await;
                        continue;
                    }
                    if waits || file.exists() {
                        continue;
                    }
                    ring.apply(id, Move::TakeBack);
                }
                match &ring.state {
                    Delivery::Handed { .. } => {
                        ring.skip(id, to, "it is in a digest the log does not show yet");
                        continue;
                    }
                    // Said already, and the fold does not show it yet: write it again only after
                    // `RETRY_AFTER` (a lost or refused write); never type it again.
                    Delivery::Delivered { written, .. } => {
                        if written.is_none_or(|t| t.elapsed() >= RETRY_AFTER) {
                            let how = format!("{} to {}", how(cycle), msg.to);
                            self.write_ring(ring, id, &how).await;
                        }
                        continue;
                    }
                    // Typed once and not seen: acknowledged if it shows, never typed again.
                    // A retransmit's id is there already (its first ring): no proof.
                    Delivery::Unseen { cycle: seen, .. } => {
                        let first = seen.is_none();
                        ring.skip(id, to, "typed once and not seen, it is not typed again");
                        // A retransmit's id is on the screen from its first ring: no proof.
                        let Some((pane, ..)) = target.as_ref().filter(|_| first) else {
                            continue;
                        };
                        let shown = crate::stuck::screen_of(&self, pane).await;
                        let kind = view.state.agents.get(to).and_then(|a| a.kind.as_deref());
                        // A row of the list of sessions may name the tell: no proof it was read.
                        if shown.as_deref().is_some_and(|t| {
                            has_id(t, id) && !crate::program::screen::session_list(kind, t)
                        }) && self.still(&key)
                        {
                            self.ack_seen(ring, id, key, cycle, &msg.to).await;
                        }
                        continue;
                    }
                    _ => {}
                }
                if msg.silent() {
                    // Never queued into a turn, nor left in its mailbox.
                    if let Some((_, state, ..)) = &target
                        && !matches!(state, AgentState::Idle | AgentState::Done)
                    {
                        let why = format!("{state:?}: a status line waits until it is idle");
                        ring.skip(id, to, why);
                        continue;
                    }
                    if woke.contains(to) {
                        ring.skip(id, to, "another ring was just typed to it");
                        continue;
                    }
                }
                if let Some(file) = mailbox {
                    let text = doorbell(
                        &view.state.sender(&msg.from, now),
                        &msg.to,
                        &msg.kind,
                        &msg.reference,
                        &text,
                        id,
                        again,
                    );
                    match post_mail(&file, &text) {
                        Ok(()) => {
                            let at = chrono::Utc::now();
                            ring.apply(
                                id,
                                Move::Post {
                                    key,
                                    cycle,
                                    file,
                                    at,
                                },
                            );
                            ring.attempts += 1;
                            bump(&self.n.rings);
                            eprintln!(
                                "agent-fleet host: {id} to {}: working, left in its mailbox for its next tool call",
                                msg.to
                            );
                        }
                        Err(err) => eprintln!("agent-fleet host: {id}: mailbox: {err}; will retry"),
                    }
                    continue;
                }
                let Some((pane, state, before, _)) = target else {
                    if mine {
                        ring.skip(id, to, "no pane on this host runs it");
                    }
                    continue;
                };
                // Never type into a blocked agent, or a busy one that cannot queue input; retry a
                // failed ring at most once a minute.
                // The chat is never written to while it works.
                let chat = self.cfg.mux.is_chat(&pane);
                let queue = !chat
                    && state == AgentState::Working
                    && crate::state::queues_input(
                        view.state.agents.get(to).and_then(|a| a.kind.as_deref()),
                    );
                // A working agent has no dialog up: the held time starts over (#1223).
                if state == AgentState::Working {
                    (ring.held, ring.alerted) = (None, false);
                }
                if !queue && !matches!(state, AgentState::Idle | AgentState::Done) {
                    ring.apply(id, Move::Block);
                    ring.skip(id, to, format!("it is {state:?}"));
                    continue;
                }
                if ring.tried.is_some_and(|t| t.elapsed() < RETRY_AFTER) {
                    continue;
                }
                if chat {
                    for_chat.entry(pane).or_default().push(seat::Due {
                        id: id.to_string(),
                        msg: msg.clone(),
                        from: view.state.sender(&msg.from, now),
                        text,
                        cycle,
                        key,
                    });
                    continue;
                }
                ring.tried = Some(Instant::now());
                // A queued ring types into a pane that may have turned blocked since the snapshot.
                if queue
                    && self
                        .panes
                        .read()
                        .running(&pane)
                        .is_none_or(|l| l.state != AgentState::Working)
                {
                    ring.skip(id, to, "its turn ended while the ring was prepared");
                    continue;
                }
                // A send into a chat with an open question answers it (#2227): read it now.
                // A card also waits for the turn to end.
                if queue && msg.kind == crate::event::TellKind::Card.wire() {
                    ring.skip(id, to, "a card waits for its turn to end");
                    continue;
                }
                match self.cfg.mux.question(&pane).await {
                    Question::Clear => {}
                    Question::Open | Question::Queued => {
                        ring.apply(id, Move::Block);
                        ring.skip(id, to, "its chat has an open question");
                        continue;
                    }
                    Question::Unread => {
                        ring.apply(id, Move::Block);
                        ring.skip(id, to, "whether its chat has a question cannot be read");
                        let why = "its chat cannot be read for an open question";
                        self.held_alert(
                            &mut ring.held,
                            &mut ring.alerted,
                            &view.state,
                            to,
                            msg,
                            why,
                        )
                        .await;
                        continue;
                    }
                }
                // herdr's state lags a dialog, `idle` or `done` with one still up too (#823): read
                // the screen before any ring, and never ring over one.
                let shown = crate::stuck::screen_of(&self, &pane).await;
                if shown
                    .as_deref()
                    .is_none_or(crate::program::screen::dialog_open)
                {
                    ring.apply(id, Move::Block);
                    ring.skip(id, to, "blocked on a dialog (or screen unreadable)");
                    let (held, alerted) = (&mut ring.held, &mut ring.alerted);
                    self.held_by_screen(held, alerted, &view.state, to, msg, shown.as_deref())
                        .await;
                    continue;
                }
                // The screen is clear: a later dialog is held from its own start.
                (ring.held, ring.alerted) = (None, false);
                // Nor at a usage or rate limit: herdr's word stands until the next screen pass
                // (#1605), which records the limit, so no alert from here.
                if shown
                    .as_deref()
                    .is_some_and(|t| crate::stuck::at_limit(&view.state, to, t, now))
                {
                    ring.apply(id, Move::Block);
                    ring.skip(id, to, "it is at its limit");
                    continue;
                }
                // Already on the screen (a retry after a missed check, or a lost
                // `msg.delivered`): acknowledge, never type it twice.
                if queue
                    && !again
                    && shown.as_deref().is_some_and(|t| has_id(t, id))
                    && self.still(&key)
                {
                    self.ack_seen(ring, id, key, cycle, &msg.to).await;
                    continue;
                }
                let devin =
                    view.state.agents.get(to).and_then(|a| a.kind.as_deref()) == Some("devin");
                let text = doorbell(
                    &view.state.sender(&msg.from, now),
                    &msg.to,
                    &msg.kind,
                    &msg.reference,
                    &text,
                    id,
                    again,
                );
                // A queued ring is already `working`: there is no new turn to wait for.
                let params = if queue {
                    json!({ "target": pane, "text": text })
                } else {
                    json!({ "target": pane, "text": text, "wait": { "until": ["working"], "timeout_ms": 20000 } })
                };
                // The pane may have changed hands while the screen was read.
                let holds =
                    self.panes.read().running(&pane).is_some_and(|l| {
                        l.agent == to && (!queue || l.state == AgentState::Working)
                    });
                // As may the role.
                let role = self
                    .view()
                    .is_ok_and(|v| v.state.recipient(&msg.to) == Some(to));
                if !holds || !role || !self.still(&key) {
                    ring.skip(id, to, "its pane, role or session changed under the ring");
                    ring.tried = None;
                    continue;
                }
                // The type and its record are work a restart would cut short; in `Draining`
                // the new process rings it again, as no `msg.delivered` was written.
                let Some(_busy) = self.ring_guard(format!("doorbell {id}")) else {
                    ring.skip(id, to, "this host restarts for an update");
                    continue;
                };
                // Right before the typing, under its lock: a prompt is appended to what the box
                // holds and submits both.
                let Some(mut typing) = self.typing_lock().await else {
                    ring.tried = None;
                    ring.skip(id, to, "another program is typing into a pane");
                    continue;
                };
                // Asked again, as the mark may be newer than the look above.
                if self.being_briefed(&pane) {
                    ring.tried = None;
                    ring.skip(id, to, "it is being briefed");
                    continue;
                }
                let kind = view.state.agents.get(to).and_then(|a| a.kind.as_deref());
                let why = match kind {
                    Some(kind) => {
                        // In a turn nothing is taken out of its box.
                        let held = match queue {
                            true => crate::stuck::in_box(&self.cfg.mux, &pane, kind).await,
                            false => crate::stuck::box_to_type(&self.cfg.mux, &pane, kind).await,
                        };
                        match held {
                            Ok(Some(InBox::SessionList)) => {
                                Some("its pane shows the program's list of sessions")
                            }
                            Ok(Some(InBox::Text(t))) if !our_ring(&view.state, &t) => {
                                Some("its input box holds unsent text")
                            }
                            Ok(_) => None,
                            // The next try is a minute off: better than typing unseen.
                            Err(_) => Some("its input box cannot be read"),
                        }
                    }
                    None => None,
                };
                if let Some(why) = why {
                    drop(typing);
                    let draft = Draft::seen(&mut drafts, to);
                    ring.apply(id, Move::Block);
                    ring.skip(id, to, why);
                    let why = format!("{why} since {}", draft.since.format("%H:%MZ"));
                    let (held, alerted) = (&mut draft.held, &mut draft.alerted);
                    self.held_alert(held, alerted, &view.state, to, msg, &why)
                        .await;
                    continue;
                }
                // Looked for again under the lock (#2851): a dialog may have opened while it
                // was waited for, the box check finds no box in one, and Enter would answer it.
                let shown = crate::stuck::screen_of(&self, &pane).await;
                if shown
                    .as_deref()
                    .is_none_or(crate::program::screen::dialog_open)
                {
                    drop(typing);
                    ring.apply(id, Move::Block);
                    ring.skip(id, to, "blocked on a dialog (or screen unreadable)");
                    let (held, alerted) = (&mut ring.held, &mut ring.alerted);
                    self.held_by_screen(held, alerted, &view.state, to, msg, shown.as_deref())
                        .await;
                    continue;
                }
                drafts.remove(to);
                woke.insert(to.to_string());
                ring.attempts += 1;
                let attempt = ring.attempts;
                bump(&self.n.rings);
                let rung = chrono::Utc::now();
                // A queued ring is written down before it is typed: a host that stops before
                // it has seen it must not type it again.
                if queue {
                    ring.apply(
                        id,
                        Move::Unsee {
                            key: key.clone(),
                            cycle,
                        },
                    );
                    if !self.save_unseen(&rings, &mut saved) {
                        if let Some(ring) = rings.get_mut(id) {
                            ring.apply(id, Move::Untyped);
                        }
                        eprintln!("agent-fleet host: {id}: not typed, it cannot be saved first");
                        continue;
                    }
                }
                // A restart that sends `/exit` holds the lock over its mark.
                let answer = match self.restart_holds(&pane) {
                    true => Err(NotTaken("a restart holds the pane".into()).into()),
                    false => {
                        typing
                            .over(herdr_call(&self.cfg.mux, "agent.prompt", params))
                            .await
                    }
                };
                drop(typing);
                let Some(ring) = rings.get_mut(id) else {
                    continue;
                };
                match answer {
                    // A retransmit's id is on the screen already (its first ring): seeing it proves
                    // nothing, so a retyped one counts as rung and waits for its `msg.read`.
                    Ok(_)
                        if queue
                            && !again
                            && self.queued_visible(&pane, id).await != Some(true) =>
                    {
                        let what = "The doorbell was typed into a busy pane and did not show there. It is not typed again.";
                        self.failed(Counted::Ring, crate::host::short(to), what);
                        eprintln!(
                            "agent-fleet host: ALERT {id} to {}: typed into a busy pane, not seen in its input after {}s (or its screen was unreadable); left pending, not typed again",
                            msg.to,
                            QUEUE_CHECK.as_secs()
                        );
                    }
                    // herdr may keep a Devin pane `working` throughout (#310): its doorbell in
                    // the transcript is the delivery, never a second typing.
                    Ok(answer)
                        if queue
                            // tmux saw it on the screen itself; its poller may not have.
                            || answer["saw_state"] == "working"
                            || self.saw_working(&pane, before).await
                            || (devin && self.queued_visible(&pane, id).await == Some(true)) =>
                    {
                        // herdr's `working` after a ring may be only the typing's redraw: a
                        // wedged codex pane flips back to `done` with no turn (#349). Recorded as
                        // seen; still acked, so it stays unread and is retransmitted.
                        let kind = view.state.agents.get(to).and_then(|a| a.kind.as_deref());
                        let observed = if queue
                            || (!no_turn.contains(to) && self.took_turn(to, kind, rung).await)
                        {
                            AgentState::Working
                        } else {
                            no_turn.insert(to.to_string());
                            let what = "The doorbell was typed, but the agent's program started no turn on it.";
                            self.failed(Counted::Ring, crate::host::short(to), what);
                            eprintln!(
                                "agent-fleet host: {id} to {}: `working` seen but no `prompt` from its program in {}s; recorded as done",
                                msg.to,
                                PROMPT_WAIT.as_secs()
                            );
                            AgentState::Done
                        };
                        // Replaced while the ring was being confirmed: what was seen is
                        // the new program's, and it is rung itself.
                        if !self.still(&key) {
                            self.forget_failures(to);
                            continue;
                        }
                        // Proven taken only for a ring typed into a pane that was not busy and
                        // whose program reported the turn it started on that prompt (#811). A
                        // queued ring can still be dropped from the input box.
                        let taken =
                            typed_taken(queue, observed, self.prompt_after(to, kind, rung, id));
                        let delivered = MsgDelivered {
                            to: to.to_string(),
                            observed,
                            rung: Some(rung),
                            attempts: Some(attempt),
                            ack: true,
                            session: None,
                            taken,
                        };
                        // A queued retransmit is only counted as rung: nothing shows it arrived.
                        if observed == AgentState::Working && !(queue && again) {
                            self.recovered(Counted::Ring, crate::host::short(to));
                        }
                        let how = format!("{} to {}", how(cycle), msg.to);
                        self.deliver(ring, id, key.clone(), cycle, delivered, &how)
                            .await;
                        self.save_unseen(&rings, &mut saved);
                    }
                    Ok(_) => {
                        let what = "The doorbell was typed, but the agent was not seen to start on it. It is tried again.";
                        self.failed(Counted::Ring, crate::host::short(to), what);
                        eprintln!(
                            "agent-fleet host: {id}: prompted, but no `working` seen; will retry"
                        )
                    }
                    Err(err) => {
                        let unsure = queue && err.downcast_ref::<NotTaken>().is_none();
                        let what = if unsure {
                            "The typing into the pane ended in an error. The doorbell may be there, so it is not typed again."
                        } else {
                            "The doorbell could not be typed into the pane. It is tried again."
                        };
                        self.failed(Counted::Ring, crate::host::short(to), what);
                        if unsure {
                            eprintln!(
                                "agent-fleet host: {id}: {err}; herdr may have it, not typed again"
                            );
                        } else {
                            eprintln!("agent-fleet host: {id}: {err}; will retry");
                            if queue {
                                ring.apply(id, Move::Untyped);
                                self.save_unseen(&rings, &mut saved);
                            }
                        }
                    }
                }
                // Gone while herdr was asked: the failure just listed is no one's to act on.
                if !self.still(&key) {
                    self.forget_failures(to);
                }
            }
            for (pane, due) in for_chat {
                self.ring_chat(&pane, &mut rings, due, &view.state).await;
            }
            self.save_unseen(&rings, &mut saved);
        }
    }

    /// Whether `agent` is one of this host's.
    fn mine(&self, agent: &str) -> bool {
        crate::agent_id::agent_host(agent) == Some(self.cfg.host.as_str())
    }

    /// `agent`'s program left: every attempt made on it is an older one now.
    pub(super) fn ended(&self, agent: &str) {
        let mut inc = self.incarnations.lock().unwrap();
        *inc.life.entry(agent.to_string()).or_default() += 1;
        // What herdr was asked before this is about the program that left.
        inc.asked.insert(agent.to_string(), Instant::now());
        drop(inc);
        self.forget_failures(agent);
    }

    /// The attempt key of `to` as it is now.
    pub(super) fn key_of(&self, to: &str) -> Key {
        let inc = self.incarnations.lock().unwrap();
        let life = inc.life.get(to).copied().unwrap_or(0);
        Key {
            to: to.to_string(),
            session: inc
                .session
                .get(&(to.to_string(), life))
                .cloned()
                .unwrap_or_default(),
            life,
        }
    }

    /// herdr says `agent` runs `session`. Another one than it said before is another program.
    /// The first one said names the attempts made before it, on disk at once: the loop may be
    /// waiting on another ring, and the host may stop before it passes again.
    ///
    /// `asked`: when herdr was asked. `false`: a later answer, or a later end of the program,
    /// was already heard.
    pub(super) fn heard_session(&self, agent: &str, session: &str, asked: Instant) -> bool {
        let mut inc = self.incarnations.lock().unwrap();
        if inc.asked.get(agent).is_some_and(|t| *t > asked) {
            return false;
        }
        inc.asked.insert(agent.to_string(), asked);
        let mut life = inc.life.get(agent).copied().unwrap_or(0);
        match inc.session.get(&(agent.to_string(), life)) {
            Some(s) if s == session => return true,
            Some(_) => {
                inc.owed_up.insert(agent.to_string());
                life += 1;
                inc.life.insert(agent.to_string(), life);
            }
            None => {
                let file = self.cfg.data_dir.join(UNSEEN);
                let named = std::fs::read(&file).ok().and_then(|t| {
                    let mut saved: BTreeMap<String, Saved> = serde_json::from_slice(&t).ok()?;
                    let mut any = false;
                    for (key, _, _) in saved.values_mut() {
                        if key.to == agent && key.session.is_empty() {
                            key.session = session.into();
                            any = true;
                        }
                    }
                    any.then_some(saved)
                });
                if let Some(saved) = named
                    && let Err(e) = write_unseen(&self.cfg.data_dir, &saved)
                {
                    eprintln!("agent-fleet host: {UNSEEN}: {e}");
                }
            }
        }
        inc.session
            .insert((agent.to_string(), life), session.into());
        true
    }

    /// Writes the attempts not to be typed again (`Unseen`, `Delivered`), if they differ from
    /// `saved`, the last bytes written. `false`: they are not on disk.
    fn save_unseen(&self, rings: &HashMap<String, Ring>, saved: &mut Vec<u8>) -> bool {
        // Held over the write: `heard_session` writes the same file.
        let inc = self.incarnations.lock().unwrap();
        let unseen: BTreeMap<String, Saved> = rings
            .iter()
            .filter_map(|(id, r)| match &r.state {
                Delivery::Unseen { key, cycle } | Delivery::Delivered { key, cycle, .. } => {
                    let report = match &r.state {
                        Delivery::Delivered { ring, .. } => Some(ring.clone()),
                        _ => None,
                    };
                    let mut key = key.clone();
                    if key.session.is_empty()
                        && let Some(s) = inc.session.get(&(key.to.clone(), key.life))
                    {
                        key.session = s.clone();
                    }
                    Some((id.clone(), (key, *cycle, report)))
                }
                _ => None,
            })
            .collect();
        let bytes = serde_json::to_vec(&unseen).unwrap_or_default();
        if bytes == *saved {
            return true;
        }
        match write_unseen(&self.cfg.data_dir, &unseen) {
            Ok(()) => {
                *saved = bytes;
                true
            }
            Err(e) => {
                eprintln!("agent-fleet host: {UNSEEN}: {e}");
                false
            }
        }
    }

    /// Whether the recipient an attempt was made on is still the one there.
    fn still(&self, key: &Key) -> bool {
        self.key_of(&key.to).same(key)
    }

    /// The ring of `id` reached its recipient: owe the `msg.delivered` and write it.
    async fn deliver(
        &self,
        ring: &mut Ring,
        id: &str,
        key: Key,
        cycle: Option<u32>,
        delivered: MsgDelivered,
        how: &str,
    ) {
        let delivered = Move::Deliver {
            key,
            cycle,
            ring: delivered,
        };
        if ring.apply(id, delivered) {
            self.write_ring(ring, id, how).await;
        }
    }

    /// Writes the `msg.delivered` a `Delivery::Delivered` owes.
    async fn write_ring(&self, ring: &mut Ring, id: &str, how: &str) {
        let Delivery::Delivered { ring: owed, .. } = &ring.state else {
            return;
        };
        let mut owed = owed.clone();
        // The log still has the session before the change: a stamp from it would mislead.
        if self.owes_up(&owed.to) {
            let why = "typed; msg.delivered waits for the agent.up of its new session";
            ring.skip(id, &owed.to, why);
            return;
        }
        owed.session = self.view().ok().and_then(|v| {
            let a = v.state.agents.get(&owed.to)?;
            Some(a.session.clone()).filter(|s| !s.is_empty())
        });
        // Checked after that read: a replacement is counted before its `agent.up` is written,
        // so the session read is never one of a program this attempt was not made on.
        if let Delivery::Delivered { key, .. } = &ring.state
            && !self.still(key)
        {
            return;
        }
        let owed = Known::MsgDelivered(owed);
        if self.publish(self.presence(owed).re(id)).await {
            ring.apply(id, Move::Written(Instant::now()));
            eprintln!("agent-fleet host: {how}: {id}");
        } else {
            eprintln!(
                "agent-fleet host: {id}: {how} but msg.delivered was not written; will retry"
            );
        }
    }

    /// A doorbell already on the agent's screen: acknowledged, not retyped.
    async fn ack_seen(&self, ring: &mut Ring, id: &str, key: Key, cycle: Option<u32>, to: &str) {
        let delivered = MsgDelivered {
            to: key.to.clone(),
            observed: AgentState::Working,
            rung: None,
            attempts: Some(ring.attempts.max(1)),
            ack: true,
            session: None,
            taken: false,
        };
        self.recovered(Counted::Ring, crate::host::short(&key.to));
        let how = format!("delivered to {to} (seen queued)");
        self.deliver(ring, id, key, cycle, delivered, &how).await;
    }

    /// After a queued ring: whether the doorbell's event id shows on the agent's screen (its
    /// input or queue area) `QUEUE_CHECK` later. Whitespace is dropped: the screen wraps lines.
    /// This host's data dir.
    fn paths(&self) -> crate::client::Paths {
        crate::client::Paths {
            dir: self.cfg.data_dir.clone(),
        }
    }

    async fn queued_visible(&self, pane: &str, id: &str) -> Option<bool> {
        tokio::time::sleep(QUEUE_CHECK).await;
        crate::stuck::screen_of(self, pane)
            .await
            .map(|t| has_id(&t, id))
    }

    /// Whether `to`'s program `kind` reported a `prompt` at or after `rung` (`after`), or before
    /// it; with `bell`, only one whose `detail` names that doorbell's event id.
    fn prompt_seen(
        &self,
        to: &str,
        kind: &str,
        rung: DateTime<Utc>,
        after: bool,
        bell: Option<&str>,
    ) -> bool {
        self.view().is_ok_and(|v| {
            v.events.iter().rev().any(|e| {
                matches!(&e.body, Body::Known(Known::AgentSignal(d))
                    if d.agent == to && d.signal == "prompt" && d.program == kind
                        && bell.is_none_or(|b| d.detail.as_deref() == Some(b)))
                    && (e.ts >= rung) == after
            })
        })
    }

    /// Whether `to`'s program reported the turn the doorbell `bell` started: a `prompt` naming
    /// it after the ring at `rung`. A person's own prompt names none.
    fn prompt_after(&self, to: &str, kind: Option<&str>, rung: DateTime<Utc>, bell: &str) -> bool {
        kind.is_some_and(|k| self.prompt_seen(to, k, rung, true, Some(bell)))
    }

    /// Whether `agent`'s program (`kind`) reported a prompt since its start at `since`: a
    /// spawn's own question about its first message. The program may stand as `?` there: the
    /// hook asks the multiplexer what is in the pane, and it may not know that early (#3290). A
    /// doorbell's proof (`prompt_seen`) takes the named program only.
    pub(crate) fn reported_prompt(&self, agent: &str, kind: &str, since: DateTime<Utc>) -> bool {
        self.view().is_ok_and(|v| {
            // The whole log: a signal is spooled first, so a newer one can stand before an older.
            v.events.iter().rev().any(|e| {
                matches!(&e.body, Body::Known(Known::AgentSignal(d))
                    if d.agent == agent && d.signal == "prompt"
                        && (d.program == kind || d.program == "?"))
                    && e.ts >= since
            })
        })
    }

    /// After a ring at `rung`: whether `to`'s program (`kind`) reported the turn it started
    /// (`prompt`), waiting up to `PROMPT_WAIT`. Only an agent whose program has reported a
    /// `prompt` under that name before is asked — a pane's name outlives a program swapped in
    /// it; for any other, herdr's `working` stays the proof.
    async fn took_turn(&self, to: &str, kind: Option<&str>, rung: DateTime<Utc>) -> bool {
        let Some(kind) = kind else {
            return true;
        };
        let seen = |after: bool| self.prompt_seen(to, kind, rung, after, None);
        if !seen(false) {
            return true;
        }
        let deadline = Instant::now() + PROMPT_WAIT;
        loop {
            if seen(true) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// `publish` for an event whose id is made from the tells it is about, so a pass that does
    /// not see it folded makes the same one again. `true`: written now.
    async fn publish_letter(&self, letters: &mut Letters, e: Envelope<Known>) -> bool {
        let (id, now) = (e.id.clone(), Instant::now());
        if !letters.due(&id, now) {
            return false;
        }
        let outcome = self.publish_outcome(e).await;
        // One neither sent nor kept is tried at the next pass.
        if !matches!(outcome, crate::host::PublishOutcome::Unwritten(_)) {
            letters.wrote(id, now);
        }
        matches!(outcome, crate::host::PublishOutcome::Written { .. })
    }

    /// Waits up to 20 s for this host to log the agent in `pane` turning `working` again.
    async fn saw_working(&self, pane: &str, before: u64) -> bool {
        let deadline = tokio::time::Instant::now() + saw_working_wait();
        loop {
            let next = self.seen.notified();
            let now = self.panes.read().running(pane).map(|l| l.working);
            if now.is_some_and(|n| n > before) {
                return true;
            }
            if tokio::time::timeout_at(deadline, next).await.is_err() {
                return false;
            }
        }
    }
}

/// Whether `text`, a box's with no white space, is a doorbell of this fleet and nothing else.
fn our_ring(state: &State, text: &str) -> bool {
    crate::tell::our_ring(text, |id| state.mail.contains_key(id))
}

/// When each letter was last written. One the host folds is not made again; one it never folds
/// would be at every pass: a post to the hub, or with the hub away a line more in the spool
/// (#2972).
#[derive(Default)]
struct Letters(HashMap<String, Instant>);

impl Letters {
    fn due(&self, id: &str, now: Instant) -> bool {
        self.0
            .get(id)
            .is_none_or(|at| now.duration_since(*at) >= LETTER_AGAIN)
    }

    fn wrote(&mut self, id: String, now: Instant) {
        self.0
            .retain(|_, at| now.duration_since(*at) < LETTER_AGAIN);
        self.0.insert(id, now);
    }
}

/// One tell's ring on this host: the state, written by `apply` alone, and its counters.
#[derive(Default)]
struct Ring {
    state: Delivery,
    /// Ring attempts so far, for `msg.delivered.attempts`.
    attempts: u32,
    /// The last typing tried: one per `RETRY_AFTER`.
    tried: Option<Instant>,
    /// Since when a dialog or an unreadable screen has held the ring, and whether its lead was told.
    held: Option<Instant>,
    alerted: bool,
    /// The last reason said for not ringing it: each is logged once.
    said: Option<String>,
    /// The line last sent into the coordinator's chat, and how often its messages held it then.
    sent: Option<(String, usize)>,
    /// A digest that named it was refused or never folded, or none came within its window: it
    /// rings as itself, in no digest again.
    alone: bool,
    /// Since when this host has held it for the coordinator's digest, on its own clock.
    held_for_digest: Option<Instant>,
}

/// By the one time of the pass, `looked`: with the clock read anew for each tell, a window that
/// ended in between was over for a younger one alone, and that one rang (#3068).
fn window_over(at: Instant, looked: Instant, longest: Duration) -> bool {
    looked.saturating_duration_since(at) >= longest
}

/// Of the tells `held` for a digest since longer than `longest`, the one that rings as itself: of
/// those first held together the oldest by date.
fn oldest_over(
    held: impl Iterator<Item = (Instant, DateTime<Utc>, String)>,
    looked: Instant,
    longest: Duration,
) -> Option<String> {
    held.filter(|(at, ..)| window_over(*at, looked, longest))
        .min()
        .map(|(.., id)| id)
}

/// The digest's window as the log names it.
fn window_text(sec: u64) -> String {
    format!("{sec} s ([tells] digest_sec)")
}

/// Why no digest was made in time, by ids and dates, never the text of a tell. `from`:
/// `TellDigestPlan::window_from`; `unwritten`: the digest this pass could not write.
fn no_digest_why(
    from: Option<&(chrono::DateTime<chrono::Utc>, Option<String>)>,
    unwritten: Option<&str>,
) -> String {
    let date = |at: &chrono::DateTime<chrono::Utc>| at.format("%Y-%m-%d %H:%M:%SZ").to_string();
    match (from, unwritten) {
        (_, Some(id)) => format!("digest {id} could not be written"),
        (Some((at, Some(id))), _) => {
            format!("the window began with digest {id}, dated {}", date(at))
        }
        (Some((at, None)), _) => format!("the oldest tell held is dated {}", date(at)),
        (None, None) => "none was due".into(),
    }
}

/// `Ring::skip` for a tell that may have no ring yet.
fn hold(rings: &mut HashMap<String, Ring>, id: &str, to: &str, why: impl Into<String>) {
    rings.entry(id.to_string()).or_default().skip(id, to, why);
}

impl Ring {
    fn is_untried(&self) -> bool {
        self.attempts == 0 && matches!(self.state, Delivery::Pending | Delivery::Handed { .. })
    }

    /// Why nothing was tried yet, for a ring of which that is so.
    fn untried(&self) -> Option<String> {
        self.said.clone().filter(|_| self.is_untried())
    }

    /// Says why `id` is not rung, unless that was the last thing said of it; `true`: said.
    fn skip(&mut self, id: &str, to: &str, why: impl Into<String>) -> bool {
        let why = why.into();
        if self.said.as_ref() == Some(&why) {
            return false;
        }
        eprintln!("agent-fleet host: {id} to {to} waits: {why}");
        self.said = Some(why);
        true
    }

    /// Moves, or changes nothing: a move `tell::next_delivery` does not list is refused.
    fn apply(&mut self, id: &str, event: Move) -> bool {
        let next = next_delivery(&self.state, &event);
        if let Some(state) = next {
            self.state = state;
            return true;
        }
        // `Aim` at the attempt under way, and a second `Block`, are no-ops by design.
        if !matches!(event, Move::Aim { .. } | Move::Block) {
            eprintln!(
                "agent-fleet host: {id}: refused {event:?} in {:?}",
                self.state
            );
        }
        false
    }
}

fn how(cycle: Option<u32>) -> &'static str {
    if cycle.is_some() {
        "retransmitted"
    } else {
        "delivered"
    }
}

/// What a restart must not forget: the tells in a pane's input, seen or not. Typing one again
/// would show it twice. Each loads as `Delivery::Unseen`, or as `Delivery::Delivered` while its
/// report is owed.
const UNSEEN: &str = "unseen-rings.json";

fn load_unseen(dir: &Path) -> HashMap<String, Ring> {
    let text = match std::fs::read_to_string(dir.join(UNSEEN)) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return HashMap::new(),
        Err(e) => {
            eprintln!("agent-fleet host: {UNSEEN}: {e}");
            return HashMap::new();
        }
    };
    let saved: HashMap<String, Saved> = serde_json::from_str(&text).unwrap_or_else(|e| {
        eprintln!("agent-fleet host: {UNSEEN}: {e}");
        HashMap::new()
    });
    saved
        .into_iter()
        .map(|(id, (key, cycle, report))| {
            let ring = Ring {
                state: match report {
                    Some(ring) => Delivery::Delivered {
                        key,
                        cycle,
                        ring,
                        written: None,
                    },
                    None => Delivery::Unseen { key, cycle },
                },
                ..Ring::default()
            };
            (id, ring)
        })
        .collect()
}

/// An attempt on disk: its key, the fold's ring count it answers, and the report owed.
type Saved = (Key, Option<u32>, Option<MsgDelivered>);

fn write_unseen(dir: &Path, unseen: &BTreeMap<String, Saved>) -> std::io::Result<()> {
    let tmp = dir.join(format!(".{UNSEEN}.tmp"));
    std::fs::write(&tmp, serde_json::to_vec(unseen)?)?;
    std::fs::rename(&tmp, dir.join(UNSEEN))
}

/// The id of the dead letter (or digest) handing over the tells `ids`: a ULID made from the whole
/// set, the earliest id's time and a stable hash (FNV-1a, the same on every host) of the sorted
/// ids. The same set handed over twice is the same event, which the hub keeps once; a larger set is
/// a new one.
pub(crate) fn dead_letter_id(ids: &[String]) -> String {
    let mut sorted: Vec<&str> = ids.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    let fnv = |seed: u64| {
        sorted.iter().fold(seed, |h, id| {
            id.bytes()
                .chain(*b"\n")
                .fold(h, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
        })
    };
    let random = (u128::from(fnv(0xcbf2_9ce4_8422_2325)) << 64
        | u128::from(fnv(0x6c62_272e_07bb_0142)))
        & ((1u128 << 80) - 1);
    let ms = sorted
        .first()
        .and_then(|id| ulid::Ulid::from_string(id).ok())
        .map_or(0, |u| u.timestamp_ms());
    ulid::Ulid::from_parts(ms, random).to_string()
}

/// Leaves a doorbell at `file` in a pane's mailbox, whole or not at all: written aside, then renamed.
fn post_mail(file: &Path, text: &str) -> std::io::Result<()> {
    let (Some(dir), Some(name)) = (file.parent(), file.file_name()) else {
        return Err(std::io::ErrorKind::InvalidInput.into());
    };
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{}.tmp", name.to_string_lossy()));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, file)
}

/// `hook mail`: takes every doorbell in `mailbox`, oldest first (ids are ULIDs), as the text the
/// agent is given; `None` with none. Each is renamed before it is read, so this and the host taking
/// it back (`remove_file`) never both have it: whichever moves it first does.
pub(crate) fn take_mail(mailbox: &Path) -> Option<String> {
    let mut names: Vec<String> = std::fs::read_dir(mailbox)
        .ok()?
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| !n.starts_with('.'))
        .collect();
    names.sort();
    let rings: Vec<String> = names
        .iter()
        .filter_map(|n| {
            let (file, taken) = (mailbox.join(n), mailbox.join(format!(".{n}.taken")));
            std::fs::rename(&file, &taken).ok()?;
            match std::fs::read_to_string(&taken) {
                Ok(text) => {
                    let _ = std::fs::remove_file(&taken);
                    Some(text)
                }
                // Put back: the host sees it still there and does not count it delivered.
                Err(err) => {
                    eprintln!("agent-fleet: mailbox {n}: {err}");
                    let _ = std::fs::rename(&taken, &file);
                    None
                }
            }
        })
        .collect();
    (!rings.is_empty()).then(|| {
        format!(
            "agent-fleet: tells sent to you while you worked. Run `agent-fleet read` now, never cut its output, and act on them:\n{}",
            rings.join("\n")
        )
    })
}

/// `hook mail`'s output, the JSON line for the harness, from the environment `var` reads: only in a
/// herdr pane, and never under Claude Code (`CLAUDECODE`), which no mailbox is for (a `claude -p`
/// a busy Devin runs inherits its pane). herdr is asked for the pane's agent only when the pane
/// has mail, within a second, so a tool call without mail costs two directory reads.
pub(crate) async fn mail_hook(
    paths: &crate::client::Paths,
    var: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    if var("HERDR_ENV").as_deref() != Some("1") || var("CLAUDECODE").is_some_and(|v| !v.is_empty())
    {
        return None;
    }
    let pane = var("HERDR_PANE_ID")?;
    let any = paths.mailbox(&pane, "x");
    let has_mail = std::fs::read_dir(any.parent()?).ok()?.flatten().any(|d| {
        std::fs::read_dir(d.path()).is_ok_and(|mut f| {
            f.any(|e| e.is_ok_and(|e| !e.file_name().to_string_lossy().starts_with('.')))
        })
    });
    if !has_mail {
        return None;
    }
    let sock = var("HERDR_SOCKET_PATH")?;
    let got = tokio::time::timeout(
        Duration::from_secs(1),
        herdr_call(
            &crate::mux::Mux::herdr(sock),
            "agent.get",
            json!({ "target": pane }),
        ),
    )
    .await
    .ok()?
    .ok()?;
    // Named as the host names it (`agent_up`): herdr's name, else the pane id.
    let name = got["agent"]["name"].as_str().unwrap_or(&pane);
    let text = take_mail(&paths.mailbox(&pane, name))?;
    let out = json!({ "hookSpecificOutput": {
        "hookEventName": "PostToolUse", "additionalContext": text } });
    Some(out.to_string())
}

#[cfg(test)]
use crate::state::MAX_RINGS;
pub(crate) use crate::state::retransmit_after;

/// Whether the doorbell's event `id` shows in `screen`; whitespace is dropped, the screen wraps.
fn has_id(screen: &str, id: &str) -> bool {
    screen.split_whitespace().collect::<String>().contains(id)
}

/// Whether a ring typed into the pane is proven taken (#811): not queued behind a turn (a queued
/// one can be dropped from the input box), the agent turned `Working`, and its program reported
/// the prompt that was the doorbell (`proven`).
fn typed_taken(queue: bool, observed: AgentState, proven: bool) -> bool {
    !queue && observed == AgentState::Working && proven
}

/// The text typed into the agent. The `[fleet …]` prefix marks it as machine-sent, never a human
/// turn. `again`: it rang before and was not read, so it says how to acknowledge, for an agent
/// that never saw a brief. `from`: the sender as `State::sender` names it.
pub fn doorbell(
    from: &str,
    to: &str,
    kind: &str,
    reference: &str,
    text: &str,
    id: &str,
    again: bool,
) -> String {
    let how = if again { "; run agent-fleet read" } else { "" };
    format!(
        "[fleet {from}→{}] {kind} {reference}: {text} (ack {id}{how})",
        short(to)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::ActorKind;
    use crate::host::tests::{
        DIALOG, FakeHerdr, agent_info, break_writes, caught_up, coordinator_role, devin_screen,
        fake_host, fake_host_cfg, host_on_fake, host_on_fake_msg, host_on_fake_prog,
        host_with_delivered, host_with_delivered_kind, observed, tell, types, until,
    };
    use crate::tell::{doorbell_id, names_tell};

    #[test]
    fn doorbell_is_prefixed() {
        let d = doorbell(
            "lead",
            "agent:h/s/impl",
            "REVIEW",
            "task:p/7",
            "please look",
            "01ABC",
            false,
        );
        assert_eq!(
            d,
            "[fleet lead→impl] REVIEW task:p/7: please look (ack 01ABC)"
        );
        let again = doorbell("a", "b", "GO", "r#1", "x", "01ABC", true);
        assert_eq!(
            again,
            "[fleet a→b] GO r#1: x (ack 01ABC; run agent-fleet read)"
        );
        assert_eq!(doorbell_id(&again), Some("01ABC"));
    }

    #[test]
    fn a_tells_line_is_read_in_the_old_and_the_new_form() {
        for line in [
            "[agent-fleet a→b] GO r#1: do (ack 9) (event 01ABC; ack: agent-fleet read)",
            "[fleet a→b] GO r#1: do (event 9) (ack 01ABC)",
        ] {
            assert_eq!(doorbell_id(line), Some("01ABC"), "{line}");
        }
        // As `agent-fleet read` and `hook unread` print it: the id closes the line.
        for line in ["x (event 01ABC)", "x (ack 01ABC)"] {
            assert!(names_tell(line, "01ABC"), "{line}");
            assert!(!names_tell(line, "01AB"), "{line}");
        }
        assert_eq!(doorbell_id("[fleet a→b] quoted (event 01ABC)"), None);
        assert_eq!(doorbell_id("my own prompt (ack 01ABC)"), None);
    }

    /// A relayed tell to `coordinator`, as another agent writes it, timestamped `at`.
    fn relay_to_coordinator(kind: &str, text: &str, at: chrono::DateTime<chrono::Utc>) -> Event {
        let mut tell = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/worker".into(),
            },
            "p",
            Known::MsgSent(MsgSent {
                to: COORDINATOR.into(),
                kind: kind.into(),
                reference: "owner/repo#1".into(),
                text: text.into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        )
        .into_event();
        tell.ts = at;
        tell
    }

    async fn host_with_delivered_prog(
        dir: &Path,
        status: &str,
        ago_min: i64,
        rings: u32,
        read: bool,
        program: &str,
        managed: bool,
    ) -> (Arc<Host>, Arc<FakeHerdr>) {
        host_with_delivered_kind(dir, status, ago_min, rings, read, program, managed, "ASK").await
    }

    /// The ring was typed, and the check that reads the screen after it is over.
    async fn rung_and_checked(fake: &FakeHerdr) {
        assert!(until(|| fake.prompts.lock().unwrap().len() == 1).await);
        tokio::time::sleep(QUEUE_CHECK * 3).await;
    }

    /// #1563: a test build reads sooner; the product waits two seconds.
    #[test]
    fn a_queued_ring_is_read_back_after_two_seconds() {
        assert_eq!(QUEUE_CHECK_SHIPPED, Duration::from_secs(2));
    }

    /// #504: a tell typed once into an agent that then restarts is rung to the new one.
    #[tokio::test]
    async fn an_unseen_ring_is_typed_again_to_a_restarted_agent() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) =
            host_on_fake_prog(dir.path(), "working", "OK", 0, "claude", ("> ", false)).await;
        rung_and_checked(&fake).await;
        assert_eq!(fake.prompts.lock().unwrap().len(), 1);
        host.agent_down("w:1", "agent left the pane").await;
        let info = json!({ "name": "a", "agent": "claude", "agent_status": "idle" });
        fake.set("idle").await;
        host.agent_up("w:1", &info).await;
        assert!(until(|| fake.prompts.lock().unwrap().len() == 2).await);
    }

    /// #504: a host restart does not type an unseen ring a second time.
    #[tokio::test]
    async fn an_unseen_ring_is_not_typed_again_after_a_host_restart() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "working", "claude", ("> ", false)).await;
        host.replica
            .lock()
            .unwrap()
            .append(&tell("OK").into_event())
            .unwrap();
        let first = tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        rung_and_checked(&fake).await;
        assert_eq!(fake.prompts.lock().unwrap().len(), 1);
        first.abort();
        let _ = first.await;
        fake.set("idle").await;
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        tokio::time::sleep(QUEUE_CHECK * 3).await;
        assert_eq!(fake.prompts.lock().unwrap().len(), 1, "typed twice");
    }

    /// #504: a host that stops between herdr taking a queued ring and seeing it on the screen
    /// does not type it again.
    #[tokio::test]
    async fn a_restart_during_the_queued_check_does_not_type_the_ring_twice() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "working", "claude", ("> ", false)).await;
        host.replica
            .lock()
            .unwrap()
            .append(&tell("OK").into_event())
            .unwrap();
        let first = tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        assert!(until(|| fake.prompts.lock().unwrap().len() == 1).await);
        first.abort();
        let _ = first.await;
        fake.set("idle").await;
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        tokio::time::sleep(QUEUE_CHECK * 3).await;
        assert_eq!(fake.prompts.lock().unwrap().len(), 1, "typed twice");
    }

    /// #504: a refused queued ring is not left on disk as typed: a restart would never ring it.
    #[tokio::test]
    async fn a_refused_queued_ring_is_not_saved_as_typed() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "working", "claude", ("> ", false)).await;
        *fake.refuse.lock().unwrap() = true;
        host.replica
            .lock()
            .unwrap()
            .append(&tell("OK").into_event())
            .unwrap();
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        assert!(until(|| fake.prompts.lock().unwrap().len() == 1).await);
        tokio::time::sleep(Duration::from_millis(500)).await;
        let saved = std::fs::read_to_string(dir.path().join(UNSEEN)).unwrap();
        assert_eq!(saved, "{}");
    }

    /// A fake host and its delivery loop with one tell to `a`; `echo`: the screen shows it.
    async fn ringing(dir: &Path, echo: bool) -> (Arc<Host>, Arc<FakeHerdr>) {
        let (host, fake, _) = fake_host(dir, "working", "claude", ("> ", echo)).await;
        host.replica
            .lock()
            .unwrap()
            .append(&tell("OK").into_event())
            .unwrap();
        (host, fake)
    }

    /// #504: the pane changes hands while the screen is read: nothing is typed into it.
    #[tokio::test]
    async fn a_queued_ring_is_not_typed_into_the_panes_next_agent() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake) = ringing(dir.path(), true).await;
        *fake.delay.lock().unwrap() = 1000;
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        assert!(until(|| !fake.reads.lock().unwrap().is_empty()).await);
        host.agent_down("w:1", "agent left the pane").await;
        let other = json!({ "name": "b", "agent": "claude", "agent_status": "working" });
        host.agent_up("w:1", &other).await;
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert!(fake.prompts.lock().unwrap().is_empty());
    }

    /// #504: a ring seen but not reported is still not typed again after a restart.
    #[tokio::test]
    async fn an_unreported_delivery_is_not_typed_again_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake) = ringing(dir.path(), true).await;
        // Neither the hub nor the spool takes a write.
        let _ = std::fs::remove_file(dir.path().join("spool.jsonl"));
        std::fs::create_dir(dir.path().join("spool.jsonl")).unwrap();
        let first = tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        assert!(until(|| fake.prompts.lock().unwrap().len() == 1).await);
        tokio::time::sleep(QUEUE_CHECK * 3).await;
        // One more pass, which saves what the loop holds now.
        host.wake.notify_one();
        tokio::time::sleep(Duration::from_millis(500)).await;
        first.abort();
        let _ = first.await;
        assert!(observed(&host).is_empty(), "the report was written");
        *fake.screen.lock().unwrap() = "> ".into();
        fake.set("idle").await;
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert_eq!(fake.prompts.lock().unwrap().len(), 1, "typed twice");
    }

    /// #504: a pane seen back at its shell ends the program its ring was typed into.
    #[tokio::test]
    async fn a_program_started_after_the_inventory_saw_a_shell_is_rung() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake) = ringing(dir.path(), false).await;
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        assert!(until(|| fake.prompts.lock().unwrap().len() == 1).await);
        tokio::time::sleep(Duration::from_millis(3000)).await;
        *fake.list.lock().unwrap() = vec![json!({ "pane_id": "w:1", "name": "a", "agent": null })];
        host.inventory().await.unwrap();
        fake.set("idle").await;
        let info = json!({ "name": "a", "agent": "claude", "agent_status": "idle" });
        host.agent_up("w:1", &info).await;
        assert!(until(|| fake.prompts.lock().unwrap().len() == 2).await);
    }

    /// #504: a row of an older `agent.list` does not bring an older session back.
    #[tokio::test]
    async fn a_stale_list_row_does_not_change_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        host.agent_up("w:2", &agent_info("b", "idle", "1")).await;
        let row = |pane: &str, name: &str| {
            let mut info = agent_info(name, "idle", "1");
            info["pane_id"] = json!(pane);
            info
        };
        *fake.list.lock().unwrap() = vec![row("w:1", "a"), row("w:2", "b")];
        *fake.delay.lock().unwrap() = 500;
        let h = host.clone();
        let scan = tokio::spawn(async move { h.pane_shells().await });
        tokio::time::sleep(Duration::from_millis(200)).await;
        host.agent_up("w:2", &agent_info("b", "idle", "2")).await;
        scan.await.unwrap().unwrap();
        assert_eq!(host.key_of("agent:h/s/b").session, "2");
    }

    /// #548: the coordinator role moves while the screen is read: the old holder is not typed to.
    #[tokio::test]
    async fn a_queued_ring_is_not_typed_to_a_holder_that_handed_the_role_over() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "working", "claude", ("> ", true)).await;
        let other = json!({ "name": "b", "agent": "claude", "agent_status": "blocked" });
        host.agent_up("w:2", &other).await;
        // BLOCKED goes direct; any other kind would wait out the root digest (#812).
        let mut told = tell("BLOCKED");
        let Known::MsgSent(m) = &mut told.body else {
            unreachable!()
        };
        m.to = COORDINATOR.into();
        for e in [coordinator_role("agent:h/s/a"), told] {
            host.replica
                .lock()
                .unwrap()
                .append(&e.into_event())
                .unwrap();
        }
        *fake.delay.lock().unwrap() = 1000;
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        assert!(until(|| !fake.reads.lock().unwrap().is_empty()).await);
        let mut moved = coordinator_role("agent:h/s/b").into_event();
        moved.ts += chrono::Duration::seconds(1);
        host.replica.lock().unwrap().append(&moved).unwrap();
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert!(fake.prompts.lock().unwrap().is_empty());
    }

    /// #548: a queued retransmit is written down before it is typed, like a first ring.
    #[tokio::test]
    async fn a_queued_retransmit_is_saved_before_it_is_typed() {
        let dir = tempfile::tempdir().unwrap();
        let (_host, fake) = host_with_delivered(dir.path(), "working", 30, 1, false).await;
        *fake.hangup.lock().unwrap() = true;
        assert!(until(|| fake.prompts.lock().unwrap().len() == 1).await);
        tokio::time::sleep(Duration::from_millis(500)).await;
        let saved = std::fs::read_to_string(dir.path().join(UNSEEN)).unwrap();
        assert_ne!(saved, "{}");
    }

    /// #548: a report owed at a restart is still written.
    #[tokio::test]
    async fn an_owed_report_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake) = ringing(dir.path(), true).await;
        break_writes(dir.path(), true);
        let first = tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        assert!(until(|| fake.prompts.lock().unwrap().len() == 1).await);
        tokio::time::sleep(Duration::from_millis(3000)).await;
        host.wake.notify_one();
        tokio::time::sleep(Duration::from_millis(500)).await;
        first.abort();
        let _ = first.await;
        break_writes(dir.path(), false);
        *fake.screen.lock().unwrap() = "> ".into();
        fake.set("idle").await;
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        assert!(until(|| !observed(&host).is_empty()).await);
        assert_eq!(fake.prompts.lock().unwrap().len(), 1);
    }

    /// #548: a list read before a sessionless replacement does not name the replacement.
    #[tokio::test]
    async fn a_row_older_than_a_restart_does_not_name_the_new_program() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let asked = Instant::now();
        host.agent_down("w:1", "agent left the pane").await;
        let info = json!({ "name": "a", "agent": "claude", "agent_status": "idle" });
        host.agent_up("w:1", &info).await;
        let row = agent_info("a", "idle", "1");
        host.note_session("agent:h/s/a", "w:1", &row, asked);
        assert_eq!(host.key_of("agent:h/s/a").session, "");
    }

    /// #504: what was typed to the old holder of a role says nothing about the new one, whose
    /// report the fold alone accepts.
    #[tokio::test]
    async fn a_new_role_holder_is_rung_after_a_ring_to_the_old_one() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "working", "claude", ("> ", false)).await;
        let other = json!({ "name": "b", "agent": "claude", "agent_status": "blocked" });
        host.agent_up("w:2", &other).await;
        // BLOCKED goes direct; any other kind would wait out the root digest (#812).
        let mut told = tell("BLOCKED");
        let Known::MsgSent(m) = &mut told.body else {
            unreachable!()
        };
        m.to = COORDINATOR.into();
        for e in [coordinator_role("agent:h/s/a"), told] {
            host.replica
                .lock()
                .unwrap()
                .append(&e.into_event())
                .unwrap();
        }
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        assert!(until(|| fake.prompts.lock().unwrap().len() == 1).await);
        tokio::time::sleep(Duration::from_millis(3000)).await;
        fake.set("idle").await;
        host.agent_up(
            "w:2",
            &json!({ "name": "b", "agent": "claude", "agent_status": "idle" }),
        )
        .await;
        let mut moved = coordinator_role("agent:h/s/b").into_event();
        moved.ts += chrono::Duration::seconds(1);
        host.replica.lock().unwrap().append(&moved).unwrap();
        host.wake.notify_one();
        assert!(until(|| fake.prompts.lock().unwrap().len() == 2).await);
    }

    /// #548: an old report rung to the last holder still rings the next one, which no digest
    /// would tell.
    #[tokio::test]
    async fn a_stale_report_rings_the_next_holder_of_the_role() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "working", "claude", ("> ", true)).await;
        let other = json!({ "name": "b", "agent": "claude", "agent_status": "working" });
        host.agent_up("w:2", &other).await;
        let mut told = tell("MERGED");
        told.ts -= chrono::Duration::hours(7);
        let Known::MsgSent(m) = &mut told.body else {
            unreachable!()
        };
        m.to = COORDINATOR.into();
        let id = told.id.clone();
        let mut rung = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::MsgDelivered(MsgDelivered {
                to: "agent:h/s/a".into(),
                observed: AgentState::Working,
                rung: None,
                attempts: Some(1),
                ack: true,
                session: None,
                taken: false,
            }),
        )
        .re(&id);
        rung.ts = chrono::Utc::now() - chrono::Duration::hours(1);
        let mut moved = coordinator_role("agent:h/s/b").into_event();
        moved.ts += chrono::Duration::seconds(1);
        for e in [
            coordinator_role("agent:h/s/a").into_event(),
            told.into_event(),
            rung.into_event(),
            moved,
        ] {
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        assert!(until(|| fake.prompts.lock().unwrap().len() == 1).await);
    }

    /// A queued ring herdr took without answering, on a host whose loop then runs `idle`.
    #[tokio::test]
    async fn a_ring_herdr_did_not_answer_for_is_not_typed_again() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "working", "claude", ("> ", false)).await;
        *fake.hangup.lock().unwrap() = true;
        host.replica
            .lock()
            .unwrap()
            .append(&tell("OK").into_event())
            .unwrap();
        let first = tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        assert!(until(|| fake.prompts.lock().unwrap().len() == 1).await);
        tokio::time::sleep(Duration::from_millis(500)).await;
        first.abort();
        let _ = first.await;
        *fake.hangup.lock().unwrap() = false;
        fake.set("idle").await;
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert_eq!(fake.prompts.lock().unwrap().len(), 1, "typed twice");
    }

    /// #504: a queued ring that cannot be written down first is not typed.
    #[tokio::test]
    async fn a_queued_ring_that_cannot_be_saved_is_not_typed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(format!(".{UNSEEN}.tmp"))).unwrap();
        let (host, fake, _) =
            host_on_fake_prog(dir.path(), "working", "OK", 0, "claude", ("> ", true)).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(fake.prompts.lock().unwrap().len(), 0);
        drop(host);
    }

    /// #504: a report owed for one program is not published as its replacement's.
    #[tokio::test]
    async fn an_owed_ring_is_not_written_for_a_replaced_agent() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let a = "agent:h/s/a";
        let mut ring = Ring {
            state: Delivery::Delivered {
                key: host.key_of(a),
                cycle: None,
                ring: MsgDelivered {
                    to: a.into(),
                    observed: AgentState::Working,
                    rung: None,
                    attempts: Some(1),
                    ack: true,
                    session: None,
                    taken: false,
                },
                written: None,
            },
            ..Ring::default()
        };
        host.agent_down("w:1", "agent left the pane").await;
        let info = json!({ "name": "a", "agent": "claude", "agent_status": "idle" });
        host.agent_up("w:1", &info).await;
        host.write_ring(&mut ring, "t", "test").await;
        assert!(observed(&host).is_empty());
    }

    /// Rings `a`, whose session herdr has not said, unseen; then herdr says `1`, then `2` (a
    /// replacement), before the loop passes again. `restart`: the host restarts in between.
    async fn unidentified_then_replaced(restart: bool) {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "working", "claude", ("> ", false)).await;
        host.replica
            .lock()
            .unwrap()
            .append(&tell("OK").into_event())
            .unwrap();
        let first = tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        assert!(until(|| fake.prompts.lock().unwrap().len() == 1).await);
        tokio::time::sleep(Duration::from_millis(3000)).await;
        if restart {
            first.abort();
            let _ = first.await;
        }
        fake.set("idle").await;
        for session in ["1", "2"] {
            let info = json!({ "name": "a", "agent": "claude", "agent_status": "idle",
                "agent_session": { "value": session } });
            host.agent_up("w:1", &info).await;
        }
        if restart {
            tokio::spawn(host.clone().delivery_loop());
        }
        host.wake.notify_one();
        assert!(until(|| fake.prompts.lock().unwrap().len() == 2).await);
    }

    #[tokio::test]
    async fn an_unidentified_attempt_is_not_taken_over_by_a_later_session() {
        unidentified_then_replaced(false).await;
    }

    #[tokio::test]
    async fn an_unidentified_attempt_keeps_its_first_session_across_a_restart() {
        unidentified_then_replaced(true).await;
    }

    /// #504: the program is replaced while its ring is being confirmed: the old ring proves
    /// nothing about the new one, which is rung itself.
    #[tokio::test]
    async fn a_ring_confirmed_after_the_agent_restarted_is_not_its_delivery() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) =
            host_on_fake_prog(dir.path(), "working", "OK", 0, "claude", ("> ", true)).await;
        assert!(until(|| fake.prompts.lock().unwrap().len() == 1).await);
        host.agent_down("w:1", "agent left the pane").await;
        fake.set("idle").await;
        let info = json!({ "name": "a", "agent": "claude", "agent_status": "idle" });
        *fake.echo.lock().unwrap() = false;
        host.agent_up("w:1", &info).await;
        tokio::time::sleep(Duration::from_millis(3000)).await;
        assert!(observed(&host).is_empty(), "{:?}", observed(&host));
    }

    /// #504: the old coordinator's hook took the doorbell; the new holder never saw it.
    #[tokio::test]
    async fn a_mailbox_take_by_the_old_role_holder_is_not_a_delivery_to_the_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host(dir.path(), "working", "devin", ("> ", true)).await;
        let other = json!({ "name": "b", "agent": "devin", "agent_status": "working" });
        host.agent_up("w:2", &other).await;
        for e in [
            coordinator_role("agent:h/s/a").into_event(),
            relay_to_coordinator("ASK", "hi", chrono::Utc::now()),
        ] {
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        assert!(until(|| has_mail(dir.path())).await);
        let mailbox = crate::client::Paths {
            dir: dir.path().into(),
        }
        .mailbox("w:1", "a");
        assert!(take_mail(&mailbox).is_some(), "a's hook takes it");
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role("agent:h/s/b").into_event())
            .unwrap();
        host.wake.notify_one();
        let to_b = crate::client::Paths {
            dir: dir.path().into(),
        }
        .mailbox("w:2", "b");
        assert!(
            until(|| std::fs::read_dir(&to_b).is_ok_and(|d| d.count() > 0)).await,
            "posted to the new holder"
        );
        assert_eq!(delivered_count(&host), 0);
    }

    fn delivered_count(host: &Host) -> usize {
        types(host).iter().filter(|t| *t == "msg.delivered").count()
    }

    #[tokio::test]
    async fn an_unread_tell_is_retransmitted_after_its_backoff_and_a_read_one_never_is() {
        // Delivered 6 min ago, once: past the 5 min first backoff. Idle, so rung as a new turn.
        let dir = tempfile::tempdir().unwrap();
        let (host, fake) = host_with_delivered(dir.path(), "idle", 6, 1, false).await;
        for _ in 0..200 {
            if !fake.prompts.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        fake.set("working").await;
        for _ in 0..200 {
            if delivered_count(&host) == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let prompts = fake.prompts.lock().unwrap().clone();
        assert_eq!(prompts.len(), 1, "{prompts:?}");
        assert!(
            prompts[0].contains("; run agent-fleet read)"),
            "{prompts:?}"
        );
        assert_eq!(
            delivered_count(&host),
            2,
            "the retransmit is a second msg.delivered"
        );

        // #803: a calm kind is retransmitted once, then rests unread.
        let dir = tempfile::tempdir().unwrap();
        let (_host, fake) =
            host_with_delivered_kind(dir.path(), "idle", 50, 2, false, "claude", true, "INFO")
                .await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(fake.prompts.lock().unwrap().is_empty());
        let dir = tempfile::tempdir().unwrap();
        let (_host, fake) =
            host_with_delivered_kind(dir.path(), "idle", 6, 1, false, "claude", true, "INFO").await;
        assert!(
            until(|| !fake.prompts.lock().unwrap().is_empty()).await,
            "its one retransmit"
        );

        // Read: never retransmitted, however long ago it was delivered, busy or not.
        let dir = tempfile::tempdir().unwrap();
        let (_host, fake) = host_with_delivered(dir.path(), "working", 50, 1, true).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(fake.prompts.lock().unwrap().is_empty());

        // Rung MAX_RINGS times: left unread, never typed again.
        let dir = tempfile::tempdir().unwrap();
        let (_host, fake) = host_with_delivered(dir.path(), "idle", 120, MAX_RINGS, false).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(fake.prompts.lock().unwrap().is_empty());

        // Twice delivered, the last 6 min ago: the backoff is now 10 min, so not yet.
        let dir = tempfile::tempdir().unwrap();
        let (_host, fake) = host_with_delivered(dir.path(), "idle", 6, 2, false).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(fake.prompts.lock().unwrap().is_empty());

        // #456: a HELD is news once — rung one time, however long ago, it never rings again,
        // alone or in a digest.
        let dir = tempfile::tempdir().unwrap();
        let (_host, fake) =
            host_with_delivered_kind(dir.path(), "idle", 50, 1, false, "claude", true, "HELD")
                .await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(
            fake.prompts.lock().unwrap().is_empty(),
            "a HELD rung once is never retransmitted"
        );
    }

    /// #460: an agent stopped on its account cannot read; its unread tell is not typed again
    /// until it works.
    #[tokio::test]
    async fn an_agent_stopped_on_its_account_is_not_rung_again() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake) = host_with_delivered(dir.path(), "idle", 6, 1, false).await;
        // The loop has not run yet (one thread, no await since its spawn).
        let sig = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::AgentSignal(AgentSignal {
                agent: "agent:h/s/a".into(),
                program: "claude".into(),
                signal: "account".into(),
                detail: Some("authentication_failed".into()),
            }),
        )
        .into_event();
        host.replica.lock().unwrap().append(&sig).unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(fake.prompts.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_unmanaged_pane_is_never_re_rung() {
        // a is `agent.up` only — no spawn record, no role: its tell's first ring was the
        // named delivery; the fleet never re-rings it on its own.
        let dir = tempfile::tempdir().unwrap();
        let (_host, fake) =
            host_with_delivered_prog(dir.path(), "idle", 6, 1, false, "claude", false).await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert!(fake.prompts.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_busy_claude_agent_gets_an_unread_tell_retyped_though_its_old_ring_is_on_screen() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake) = host_with_delivered(dir.path(), "working", 6, 1, false).await;
        for _ in 0..200 {
            if delivered_count(&host) == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(fake.prompts.lock().unwrap().len(), 1);
        assert_eq!(delivered_count(&host), 2);
    }

    #[test]
    fn a_hand_over_id_is_the_same_for_the_same_set_and_new_for_a_larger_one() {
        let (a, b, c) = (
            ulid::Ulid::new().to_string(),
            ulid::Ulid::new().to_string(),
            ulid::Ulid::new().to_string(),
        );
        let ab = dead_letter_id(&[a.clone(), b.clone()]);
        assert_eq!(ab, dead_letter_id(&[b.clone(), a.clone()]), "any order");
        assert_ne!(
            ab,
            dead_letter_id(&[a.clone(), b.clone(), c]),
            "a larger set is a new event"
        );
        assert_ne!(ab, dead_letter_id(std::slice::from_ref(&a)));
        assert!(ulid::Ulid::from_string(&ab).is_ok());
        let first = ulid::Ulid::from_string(&a).unwrap().timestamp_ms();
        assert_eq!(ulid::Ulid::from_string(&ab).unwrap().timestamp_ms(), first);
        // Pinned: every host, every build, computes the same id.
        assert_eq!(
            dead_letter_id(&["01M7TX00000000000000000000".into()]),
            "01M7TX0000HT0BP7S8N0Q4DNT9"
        );
    }

    #[test]
    fn retransmits_back_off_from_five_minutes_doubling_to_an_hour() {
        let m = chrono::Duration::minutes;
        let got: Vec<_> = (1..=6).map(retransmit_after).collect();
        assert_eq!(got, vec![m(5), m(10), m(20), m(40), m(60), m(60)]);
    }

    #[tokio::test]
    async fn an_idle_agent_is_rung_once_and_delivery_follows_logged_working() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = host_on_fake(dir.path(), "idle").await;
        let delivered = || types(&host).contains(&"msg.delivered".to_string());
        for _ in 0..200 {
            if !fake.prompts.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        // Prompted, but the agent has not turned working: no delivery may be claimed yet.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!delivered(), "delivered before working was observed");
        fake.set("working").await;
        for _ in 0..200 {
            if delivered() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let t = types(&host);
        let working = t
            .iter()
            .position(|t| t == "agent.state")
            .expect("working logged");
        let delivered = t
            .iter()
            .position(|t| t == "msg.delivered")
            .expect("delivered");
        assert!(working < delivered, "{t:?}");
        let prompts = fake.prompts.lock().unwrap().clone();
        assert_eq!(prompts.len(), 1);
        assert!(
            prompts[0].starts_with("[fleet lead→a] FYI x: hi"),
            "{prompts:?}"
        );
    }

    /// #3260: what is typed on the card of a refused coordinator is rung into its pane, though it
    /// stands stopped on quota for an error its program signalled.
    #[tokio::test]
    async fn a_coordinator_stopped_on_a_refusal_is_still_rung() {
        for status in ["idle", "done"] {
            let dir = tempfile::tempdir().unwrap();
            let (host, fake, _) = fake_host(dir.path(), status, "claude", ("> ", true)).await;
            let write = |body: Known| {
                let e = host.presence(body).into_event();
                host.replica.lock().unwrap().append(&e).unwrap();
            };
            let me = "agent:h/s/a";
            let role = coordinator_role(me).into_event();
            host.replica.lock().unwrap().append(&role).unwrap();
            write(Known::AgentSignal(crate::event::AgentSignal {
                agent: me.into(),
                program: "claude".into(),
                signal: "error".into(),
                detail: Some("API Error: 402 This request requires more credits".into()),
            }));
            write(Known::AgentStuck(crate::event::AgentStuck {
                agent: me.into(),
                cause: Some(crate::event::StuckCause::Quota),
                detail: "refused".into(),
                until: None,
                session: host.view().unwrap().state.session_of(me),
            }));
            let state = host.view().unwrap().state.clone();
            assert!(crate::stuck::limited(&state, me, chrono::Utc::now()));
            let mut answer = tell("ANSWER");
            if let Known::MsgSent(m) = &mut answer.body {
                m.to = crate::event::COORDINATOR.into();
            }
            // As the hub writes the answer of a card (`answer_tell`).
            answer.actor = Actor {
                kind: ActorKind::Human,
                id: "human:board".into(),
            };
            host.replica
                .lock()
                .unwrap()
                .append(&answer.into_event())
                .unwrap();
            tokio::spawn(host.clone().delivery_loop());
            host.wake.notify_one();
            assert!(
                until(|| !fake.prompts.lock().unwrap().is_empty()).await,
                "{status}: not rung"
            );
            let prompts = fake.prompts.lock().unwrap().clone();
            assert!(prompts[0].contains("ANSWER x: hi"), "{prompts:?}");
        }
    }

    #[tokio::test]
    async fn a_status_report_that_waited_out_a_reconnect_goes_to_the_coordinator_in_a_digest() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = host_on_fake_msg(dir.path(), "idle", "MERGED", 20).await;
        let digests = || {
            host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .into_iter()
                .filter_map(|e| match e.body {
                    Body::Known(Known::MsgSent(m)) if m.kind == "DEADLETTER" => Some(m),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        for _ in 0..200 {
            if !digests().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        for _ in 0..3 {
            host.wake.notify_one();
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let got = digests();
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0]
                .text
                .starts_with("1 status report unread over 6 h:\n- 20h"),
            "{}",
            got[0].text
        );
        assert_eq!(got[0].closes.len(), 1);
        assert!(
            fake.prompts.lock().unwrap().is_empty(),
            "a 20 h old MERGED rang"
        );
        assert!(
            !types(&host).contains(&"msg.delivered".to_string()),
            "nothing is closed unrung"
        );
    }

    #[tokio::test]
    async fn an_expired_tell_goes_to_the_coordinator_once_and_is_never_rung() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = host_on_fake_msg(dir.path(), "idle", "ASK", 25).await;
        let dead = || {
            let log = host.replica.lock().unwrap().all().unwrap();
            log.into_iter()
                .filter(
                    |e| matches!(&e.body, Body::Known(Known::MsgSent(m)) if m.kind == "DEADLETTER"),
                )
                .collect::<Vec<_>>()
        };
        for _ in 0..200 {
            if !dead().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        // More passes: it is handed over once, never again.
        for _ in 0..3 {
            host.wake.notify_one();
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let got = dead();
        assert_eq!(got.len(), 1, "{got:?}");
        let Body::Known(Known::MsgSent(m)) = &got[0].body else {
            unreachable!()
        };
        assert_eq!(m.to, "coordinator");
        assert!(m.text.contains("from agent:h/s/lead to agent:h/s/a") && m.text.ends_with("] hi"));
        assert!(
            fake.prompts.lock().unwrap().is_empty(),
            "an expired tell is never rung"
        );
        let view = host.view().unwrap();
        assert!(
            view.state.msgs().values().all(|m| m.kind == "DEADLETTER"),
            "the original is closed"
        );
        // A replay of the same hand-over is the same event: the hub keeps one.
        let orig = got[0].re.clone().unwrap();
        assert_eq!(dead_letter_id(&[orig]), got[0].id);
    }

    /// The task `task:p/1`, ended by its owner: created, assigned to `a`, completed.
    fn ended_task(host: &Host) {
        let created = Envelope::new(
            host.actor(),
            "p",
            Known::TaskCreated(TaskCreated {
                title: "work".into(),
                url: None,
            }),
        )
        .task("task:p/1");
        let assign = Envelope::new(
            host.actor(),
            "p",
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: "agent:h/s/a".into(),
                lead: None,
            }),
        )
        .task("task:p/1");
        let done = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/a".into(),
            },
            "p",
            Known::TaskState(TaskStateChanged {
                state: crate::event::TaskState::Completed,
                reason: None,
            }),
        )
        .task("task:p/1")
        .re(&assign.id);
        for e in [created, assign, done] {
            host.replica
                .lock()
                .unwrap()
                .append(&e.into_event())
                .unwrap();
        }
    }

    /// A tell of `kind` on `task:p/1`, sent 25 h ago.
    fn expired_task_tell(kind: &str) -> Event {
        let mut msg = tell(kind).into_event();
        if let Body::Known(Known::MsgSent(m)) = &mut msg.body {
            m.reference = "task:p/1".into();
        }
        msg.ts -= chrono::Duration::hours(25);
        msg
    }

    /// #456: an expired quiet tell tied to an ended task is dropped at the host's word — one
    /// `msg.delivered` with `attempts` 0, no `DEADLETTER` to the coordinator, never rung.
    #[tokio::test]
    async fn an_expired_quiet_tell_tied_to_an_ended_task_is_dropped_not_dead_lettered() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        // The task the tell speaks of, ended by its owner before the tell expired.
        ended_task(&host);
        let msg = expired_task_tell("DONE");
        let tell_id = msg.id.clone();
        host.replica.lock().unwrap().append(&msg).unwrap();
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        // Several passes: no dead letter ever, no ring.
        for _ in 0..6 {
            tokio::time::sleep(Duration::from_millis(150)).await;
            host.wake.notify_one();
        }
        let log = host.replica.lock().unwrap().all().unwrap();
        assert!(
            !log.iter().any(
                |e| matches!(&e.body, Body::Known(Known::MsgSent(m)) if m.kind == "DEADLETTER")
            ),
            "never dead-lettered"
        );
        let drops: Vec<_> = log
            .iter()
            .filter(|e| {
                matches!(&e.body, Body::Known(Known::MsgDelivered(d)) if d.attempts == Some(0))
                    && e.re.as_deref() == Some(tell_id.as_str())
            })
            .collect();
        assert_eq!(
            drops.len(),
            1,
            "dropped once, at the host's word: {drops:?}"
        );
        assert!(
            fake.prompts.lock().unwrap().is_empty(),
            "an expired tell is never rung"
        );
        let view = host.view().unwrap();
        assert!(
            view.state.mail.get(&tell_id).is_none_or(|m| !m.queued()),
            "the tell is closed: {:?}",
            view.state.mail.get(&tell_id).map(|m| m.state())
        );
    }

    /// #456: an expired action tell — `READY`, `ASK`, `HANDOFF` — keeps the dead-letter
    /// fallback even tied to an ended task: the coordinator can still reopen or respawn it.
    #[tokio::test]
    async fn an_expired_action_tell_tied_to_an_ended_task_still_dead_letters() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        ended_task(&host);
        let msg = expired_task_tell("ASK");
        let tell_id = msg.id.clone();
        host.replica.lock().unwrap().append(&msg).unwrap();
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        for _ in 0..200 {
            let dead = host.replica.lock().unwrap().all().unwrap().into_iter().any(
                |e| matches!(&e.body, Body::Known(Known::MsgSent(m)) if m.kind == "DEADLETTER"),
            );
            if dead {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let log = host.replica.lock().unwrap().all().unwrap();
        assert!(
            log.iter().any(|e| {
                matches!(&e.body, Body::Known(Known::MsgSent(m)) if m.kind == "DEADLETTER")
                    && e.re.as_deref() == Some(tell_id.as_str())
            }),
            "dead-lettered to the coordinator"
        );
        assert!(
            !log.iter().any(|e| {
                matches!(&e.body, Body::Known(Known::MsgDelivered(d)) if d.attempts == Some(0))
                    && e.re.as_deref() == Some(tell_id.as_str())
            }),
            "never dropped unrung"
        );
        assert!(
            fake.prompts.lock().unwrap().is_empty(),
            "an expired tell is never rung"
        );
    }

    /// `a`'s codex hook reporting `signal`, `ago` before now.
    fn codex_signal(signal: &str, ago: chrono::Duration) -> Event {
        let mut e = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/a".into(),
            },
            "p",
            Known::AgentSignal(AgentSignal {
                agent: "agent:h/s/a".into(),
                program: "codex".into(),
                signal: signal.into(),
                detail: None,
            }),
        )
        .into_event();
        e.ts -= ago;
        e
    }

    /// Rings a `done` codex pane whose hook has reported a prompt before; the ring draws a
    /// `working` blip, then `prompted` says whether codex reports the turn. The recorded
    /// `observed` state of the delivery.
    async fn ring_codex(dir: &Path, prompted: bool) -> (Arc<Host>, Vec<AgentState>) {
        let (host, fake, _) = fake_host(dir, "done", "codex", ("> ", false)).await;
        host.replica
            .lock()
            .unwrap()
            .append(&codex_signal("prompt", chrono::Duration::hours(1)))
            .unwrap();
        host.replica
            .lock()
            .unwrap()
            .append(&tell("ASK").into_event())
            .unwrap();
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        for _ in 0..200 {
            if !fake.prompts.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        fake.set("working").await;
        if prompted {
            host.replica
                .lock()
                .unwrap()
                .append(&codex_signal("prompt", chrono::Duration::zero()))
                .unwrap();
        }
        fake.set("done").await;
        for _ in 0..200 {
            if delivered_count(&host) == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let got = observed(&host);
        (host, got)
    }

    #[tokio::test]
    async fn a_codex_ring_without_its_prompt_signal_is_recorded_as_seen_done() {
        // #349: a wedged codex pane flips `working` for a second at each ring and takes no
        // turn. Its hook's `prompt` is the proof; without it the record says what was seen.
        let dir = tempfile::tempdir().unwrap();
        let (host, got) = ring_codex(dir.path(), false).await;
        assert_eq!(got, vec![AgentState::Done]);
        assert_eq!(host.n.ring_failures.load(Ordering::Relaxed), 1);
        // Still an acked delivery: unread, retransmitted on the usual backoff.
        assert_eq!(host.view().unwrap().state.unread().len(), 1);
        let dir = tempfile::tempdir().unwrap();
        let (host, got) = ring_codex(dir.path(), true).await;
        assert_eq!(got, vec![AgentState::Working]);
        assert_eq!(host.n.ring_failures.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn another_programs_old_prompt_proves_no_hook_for_the_agent_now_in_the_pane() {
        // A pane's name outlives a program swapped in it: claude's prompts under the name say
        // nothing of the codex now there, so herdr's `working` stays the proof.
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "done", "codex", ("> ", false)).await;
        let mut old = codex_signal("prompt", chrono::Duration::hours(1));
        if let Body::Known(Known::AgentSignal(d)) = &mut old.body {
            d.program = "claude".into();
        }
        host.replica.lock().unwrap().append(&old).unwrap();
        host.replica
            .lock()
            .unwrap()
            .append(&tell("ASK").into_event())
            .unwrap();
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        for _ in 0..200 {
            if !fake.prompts.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        fake.set("working").await;
        for _ in 0..200 {
            if delivered_count(&host) == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(observed(&host), vec![AgentState::Working]);
        assert_eq!(host.n.ring_failures.load(Ordering::Relaxed), 0);
    }

    /// A tell from this host's watch to `a`, sent `ago_min` ago.
    fn host_line(host: &Host, kind: &str, ago_min: i64) {
        let mut e = tell(kind).into_event();
        e.actor = crate::event::Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        e.ts -= chrono::Duration::minutes(ago_min);
        // The log keeps an `UNREAD` letter only while the tell it names is queued: here one of
        // `a`'s own, to an agent with no pane.
        if kind == "UNREAD" {
            let mut unread = tell("ASK").into_event();
            unread.actor.id = "agent:h/s/a".into();
            if let Body::Known(Known::MsgSent(d)) = &mut unread.body {
                d.to = "agent:h/s/lead".into();
            }
            e.re = Some(unread.id.clone());
            host.replica.lock().unwrap().append(&unread).unwrap();
        }
        host.replica.lock().unwrap().append(&e).unwrap();
        host.wake.notify_one();
    }

    /// #1930: an agent idle at its prompt has no next turn to read a status line at.
    #[tokio::test]
    async fn a_status_line_rings_an_agent_that_has_been_idle_for_long() {
        for kind in ["IDLE", "SLOW", "UNREAD"] {
            let dir = tempfile::tempdir().unwrap();
            let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
            host_line(&host, kind, 20);
            tokio::spawn(host.clone().delivery_loop());
            host.wake.notify_one();
            assert!(until(|| !fake.prompts.lock().unwrap().is_empty()).await);
            let typed = fake.prompts.lock().unwrap()[0].clone();
            assert!(typed.contains(&format!(" {kind} ")), "{typed}");
            fake.set("working").await;
            assert!(until(|| types(&host).contains(&"msg.delivered".to_string())).await);
        }
    }

    /// #1930, #1162: a working agent is not typed a status line; it rings when the turn ends.
    #[tokio::test]
    async fn a_status_line_waits_while_the_agent_works() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "working", "claude", ("> ", true)).await;
        host_line(&host, "IDLE", 1);
        host.replica
            .lock()
            .unwrap()
            .append(&tell("ASK").into_event())
            .unwrap();
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        // The agent's own tell is queued: the pass that typed it left the line.
        assert!(until(|| types(&host).contains(&"msg.delivered".to_string())).await);
        assert_eq!(fake.prompts.lock().unwrap().len(), 1);
        assert!(fake.prompts.lock().unwrap()[0].contains(" ASK "));
        fake.set("idle").await;
        host.wake.notify_one();
        assert!(until(|| fake.prompts.lock().unwrap().len() == 2).await);
        assert!(fake.prompts.lock().unwrap()[1].contains(" IDLE "));
    }

    /// #2548: the turn of an agent brought back after a crash is no status line.
    #[tokio::test]
    async fn a_back_rings_at_once_and_only_once() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        host_line(&host, "BACK", 0);
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        assert!(until(|| !fake.prompts.lock().unwrap().is_empty()).await);
        let typed = fake.prompts.lock().unwrap()[0].clone();
        assert!(typed.contains(" BACK "), "{typed}");

        // Rung once 50 min ago and not read: a kind of the usual number of rings is due again.
        for (kind, due) in [("ASK", true), ("BACK", false)] {
            let dir = tempfile::tempdir().unwrap();
            let (_host, fake) =
                host_with_delivered_kind(dir.path(), "idle", 50, 1, false, "claude", true, kind)
                    .await;
            let rung = || !fake.prompts.lock().unwrap().is_empty();
            if due {
                assert!(until(rung).await, "{kind}");
            } else {
                tokio::time::sleep(Duration::from_millis(500)).await;
                assert!(!rung(), "{kind}");
            }
        }
    }

    /// #1930: a status line is rung once, however long it then stays unread.
    #[tokio::test]
    async fn a_status_line_rung_once_is_not_rung_again() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let append = |e: crate::event::Event| host.replica.lock().unwrap().append(&e).unwrap();
        let actor = |kind, id: &str| crate::event::Actor {
            kind,
            id: id.into(),
        };
        // In the fleet tree: a pane outside it is never rung again for any tell.
        for (agent, level, lead) in [
            ("agent:h/s/a", Level::Implementer, Some("agent:h/s/lead")),
            ("agent:h/s/lead", Level::RootCoordinator, None),
        ] {
            let role = Known::AgentRole(AgentRole {
                agent: agent.into(),
                level: Some(level),
                lead: lead.map(Into::into),
                domain: None,
            });
            append(Envelope::new(actor(ActorKind::Agent, agent), "p", role).into_event());
        }
        // Both rung once 50 min ago and unread. The line's id sorts first, so without its cap
        // it is typed before the lead's `ASK`, which is due again.
        let now = chrono::Utc::now();
        for (id, kind, from) in [
            (
                "01ARZ3NDEKTSV4RRFFQ69G5FAV",
                "SLOW",
                actor(ActorKind::Host, "host:h"),
            ),
            (
                "01BX5ZZKBKACTAV9WEVGEMMVRZ",
                "ASK",
                actor(ActorKind::Agent, "agent:h/s/lead"),
            ),
        ] {
            let mut sent = tell(kind).into_event();
            (sent.id, sent.actor) = (id.into(), from);
            sent.ts = now - chrono::Duration::hours(1);
            append(sent);
            let rung = Known::MsgDelivered(MsgDelivered {
                to: "agent:h/s/a".into(),
                observed: AgentState::Working,
                rung: None,
                attempts: Some(1),
                ack: true,
                session: None,
                taken: false,
            });
            let mut rung = Envelope::new(actor(ActorKind::Host, "host:h"), "p", rung).into_event();
            rung.re = Some(id.into());
            rung.ts = now - chrono::Duration::minutes(50);
            append(rung);
        }
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        assert!(until(|| !fake.prompts.lock().unwrap().is_empty()).await);
        let typed = fake.prompts.lock().unwrap()[0].clone();
        assert!(typed.contains(" ASK "), "{typed}");
    }

    /// #1930: a host that drains for an update still rings while it waits for other work.
    #[tokio::test]
    async fn a_draining_host_rings_while_other_work_holds_the_restart() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let _spawn = host.busy_guard("spawn of x");
        let until_at = tokio::time::Instant::now() + Duration::from_secs(600);
        assert!(host.drain("abc".into(), until_at));
        host.replica
            .lock()
            .unwrap()
            .append(&tell("ASK").into_event())
            .unwrap();
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        assert!(until(|| !fake.prompts.lock().unwrap().is_empty()).await);
    }

    #[test]
    fn a_skip_is_said_once_for_each_reason() {
        let mut ring = Ring::default();
        assert!(ring.skip("e", "agent:h/s/a", "it is Blocked"));
        assert!(!ring.skip("e", "agent:h/s/a", "it is Blocked"));
        assert!(ring.skip("e", "agent:h/s/a", "it is at its limit"));
    }

    #[tokio::test]
    async fn a_busy_claude_agent_gets_the_tell_queued() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = host_on_fake_msg(dir.path(), "working", "OK", 0).await;
        for _ in 0..200 {
            if types(&host).contains(&"msg.delivered".to_string()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(fake.prompts.lock().unwrap().len(), 1);
        assert!(types(&host).contains(&"msg.delivered".to_string()));
    }

    #[tokio::test]
    async fn a_busy_claude_agents_screen_is_read_by_pane_not_by_name() {
        // A name can be missing or shared across herdr sessions; the pane is the one agent.
        let dir = tempfile::tempdir().unwrap();
        let (_host, fake, _) =
            host_on_fake_prog(dir.path(), "working", "OK", 0, "claude", ("> ", true)).await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        let reads = fake.reads.lock().unwrap().clone();
        assert!(!reads.is_empty(), "the screen was read");
        assert!(reads.iter().all(|t| t == "w:1"), "{reads:?}");
    }

    #[tokio::test]
    async fn a_busy_claude_agent_on_a_dialog_is_not_rung() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) =
            host_on_fake_prog(dir.path(), "working", "OK", 0, "claude", (DIALOG, true)).await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert!(
            fake.prompts.lock().unwrap().is_empty(),
            "typed over a dialog"
        );
        assert!(!types(&host).contains(&"msg.delivered".to_string()));
    }

    /// #823: herdr reported `idle` with an `AskUserQuestion` dialog still up, and the ring was
    /// typed as the human's answer.
    #[tokio::test]
    async fn an_idle_agent_on_a_dialog_is_not_rung_until_it_closes() {
        not_rung_over_a_dialog_until_it_closes("idle").await;
    }

    #[tokio::test]
    async fn a_done_agent_on_a_dialog_is_not_rung_until_it_closes() {
        not_rung_over_a_dialog_until_it_closes("done").await;
    }

    #[tokio::test]
    async fn an_idle_agent_whose_screen_cannot_be_read_is_not_rung() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        // The watcher reads an idle agent's screen too: only the ring's read counts below.
        caught_up(&host, &fake, ("idle", AgentState::Idle)).await;
        fake.reads.lock().unwrap().clear();
        *fake.unreadable.lock().unwrap() = true;
        host.replica
            .lock()
            .unwrap()
            .append(&tell("OK").into_event())
            .unwrap();
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        assert!(
            until(|| !fake.reads.lock().unwrap().is_empty()).await,
            "read"
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(fake.prompts.lock().unwrap().is_empty(), "typed unread");
        assert!(fake.keys.lock().unwrap().is_empty(), "keys sent unread");
        assert!(!types(&host).contains(&"msg.delivered".to_string()));
    }

    /// #832: a ring held past `HELD_ALERT` tells its lead once, naming the cause.
    #[tokio::test]
    async fn a_ring_held_by_an_unreadable_screen_alerts_the_lead_once() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        *fake.unreadable.lock().unwrap() = true;
        let implementer = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/lead".into(),
            },
            "p",
            Known::AgentRole(AgentRole {
                agent: "agent:h/s/a".into(),
                level: Some(Level::Implementer),
                lead: Some("agent:h/s/lead".into()),
                domain: None,
            }),
        );
        for e in [coordinator_role("agent:h/s/lead"), implementer, tell("OK")] {
            host.replica
                .lock()
                .unwrap()
                .append(&e.into_event())
                .unwrap();
        }
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        let alerts = || {
            host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter_map(|e| match &e.body {
                    Body::Known(Known::MsgSent(m)) if m.kind == "STALLED" => Some(m.text.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        // The held ring is retried after `RETRY_AFTER`, and alerts once `HELD_ALERT` has passed.
        for _ in 0..3 {
            tokio::time::sleep(RETRY_AFTER + Duration::from_millis(100)).await;
            host.wake.notify_one();
        }
        assert!(until(|| !alerts().is_empty()).await, "no alert");
        tokio::time::sleep(RETRY_AFTER * 2).await;
        host.wake.notify_one();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let a = alerts();
        assert_eq!(a.len(), 1, "{a:?}");
        assert!(a[0].contains("screen unreadable"), "{}", a[0]);
    }

    /// Claude Code's box holding `inside`, styled as herdr reads it.
    fn box_holding(inside: &str) -> String {
        let rule = format!("\x1b[38;2;136;136;136m{}\x1b[0m", "─".repeat(20));
        format!("⏺ Done.\n{rule}\n❯\u{a0}{inside}\n{rule}\n  ? for shortcuts\n")
    }

    /// The coordinator, one tell to `a`, and `a` idle with `inside` in its box. `a` is the
    /// coordinator's implementer, or with `root` the coordinator itself.
    async fn told_with_a_box(
        dir: &std::path::Path,
        root: bool,
        inside: impl Fn(&str) -> String,
    ) -> (Arc<Host>, Arc<FakeHerdr>) {
        let (host, fake, _) = fake_host(dir, "idle", "claude", ("> ", false)).await;
        caught_up(&host, &fake, ("idle", AgentState::Idle)).await;
        let mut tell = tell("OK").into_event();
        // Older than the coordinator's digest window, so its digest goes at once.
        tell.ts = chrono::Utc::now() - chrono::Duration::minutes(10);
        *fake.screen.lock().unwrap() = box_holding(&inside(&tell.id));
        let lead = if root {
            "agent:h/s/a"
        } else {
            "agent:h/s/lead"
        };
        let mut events = vec![coordinator_role(lead).into_event()];
        if !root {
            let role = Known::AgentRole(AgentRole {
                agent: "agent:h/s/a".into(),
                level: Some(Level::Implementer),
                lead: Some(lead.into()),
                domain: None,
            });
            let by = Actor {
                kind: ActorKind::Agent,
                id: lead.into(),
            };
            events.push(Envelope::new(by, "p", role).into_event());
        }
        events.push(tell);
        for e in events {
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        (host, fake)
    }

    fn stalled(host: &Host) -> Vec<String> {
        let all = host.replica.lock().unwrap().all().unwrap();
        all.iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::MsgSent(m)) if m.kind == "STALLED" => Some(m.text.clone()),
                _ => None,
            })
            .collect()
    }

    /// #2566: a ring is never typed into a person's half-written text; the lead is told once,
    /// without the words, and the ring goes when the text is gone.
    #[tokio::test]
    async fn typed_text_holds_the_ring_until_it_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake) = told_with_a_box(dir.path(), false, |_| "half a thought".into()).await;
        for _ in 0..4 {
            tokio::time::sleep(RETRY_AFTER + Duration::from_millis(100)).await;
            host.wake.notify_one();
        }
        assert!(until(|| !stalled(&host).is_empty()).await, "no alert");
        assert!(fake.prompts.lock().unwrap().is_empty(), "typed over it");
        let told = stalled(&host);
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].contains("holds unsent text since "), "{}", told[0]);
        assert!(!told[0].contains("half"), "{}", told[0]);

        *fake.screen.lock().unwrap() = box_holding("");
        tokio::time::sleep(RETRY_AFTER + Duration::from_millis(100)).await;
        host.wake.notify_one();
        assert!(until(|| !fake.prompts.lock().unwrap().is_empty()).await);
    }

    /// A suggestion (SGR 2), and a doorbell of ours whose Enter did not land, hold nothing.
    #[tokio::test]
    async fn a_suggestion_or_our_own_ring_in_the_box_holds_nothing() {
        let suggestion = |_: &str| "\x1b[2mTry the tests\x1b[0m".to_string();
        let ours = |id: &str| format!("[fleet lead→a] OK r#1: go (ack {id})");
        let again =
            |id: &str| format!("[fleet lead→a] OK r#1: go (ack {id}; run agent-fleet read)");
        // #3045: it begins with a version number, which is no choice of a menu.
        let version = |_: &str| "\x1b[2m0.1.14 is cut, push PR 1\x1b[0m".to_string();
        for inside in [
            &suggestion as &dyn Fn(&str) -> String,
            &version,
            &ours,
            &again,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (_host, fake) = told_with_a_box(dir.path(), false, inside).await;
            assert!(until(|| !fake.prompts.lock().unwrap().is_empty()).await);
        }
    }

    use futures_util::future::join_all;

    /// #2822: what is left of a terminal's answers, each form as it was seen in a box.
    const STRAY: [&str; 6] = ["8;3R", "84;3R", "9;3R", "[69;3R", "3Rc", "8;3R84;3R"];

    /// #2822: nobody typed them, so they hold no ring, and are taken out before it is typed.
    #[tokio::test]
    async fn the_left_over_of_a_terminals_answer_is_cleared_before_the_ring() {
        let held = join_all(STRAY.map(async |stray| {
            let dir = tempfile::tempdir().unwrap();
            let (_host, fake) = told_with_a_box(dir.path(), false, |_| stray.into()).await;
            let rung = until(|| !fake.prompts.lock().unwrap().is_empty()).await;
            let screen = crate::program::screen::plain(&fake.screen.lock().unwrap());
            (!rung || screen.contains(stray)).then_some((stray, rung))
        }));
        let held: Vec<_> = held.await.into_iter().flatten().collect();
        assert!(held.is_empty(), "held, or typed behind it: {held:?}");
    }

    /// #2822: nor do they keep a pane from being closed.
    #[tokio::test]
    async fn the_left_over_of_a_terminals_answer_is_no_unsent_draft() {
        let kept = join_all(STRAY.map(async |stray| {
            let dir = tempfile::tempdir().unwrap();
            let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", false)).await;
            *fake.screen.lock().unwrap() = box_holding(stray);
            let mut a = host.view().unwrap().state.agents["agent:h/s/a"].clone();
            a.state = AgentState::Idle;
            a.kind = Some("claude".into());
            let quiet = crate::retire::pane_quiet(&host.cfg.mux, &a, "w:1").await;
            quiet.err().map(|why| (stray, why))
        }));
        let kept: Vec<_> = kept.await.into_iter().flatten().collect();
        assert!(kept.is_empty(), "{kept:?}");
    }

    /// #2822: a lone letter, and an answer with anything more, are a person's: kept as they are.
    #[tokio::test]
    async fn a_lone_letter_or_an_answer_with_a_word_more_is_a_persons_text() {
        let texts = [
            "R",
            "c",
            "Rc",
            "8;3Rx",
            "8;3R wait",
            "see 8;3R",
            "8;3",
            "12",
        ];
        join_all(texts.map(async |text| {
            let dir = tempfile::tempdir().unwrap();
            let (_host, fake) = told_with_a_box(dir.path(), false, |_| text.into()).await;
            tokio::time::sleep(RETRY_AFTER * 2).await;
            assert!(
                !fake.reads.lock().unwrap().is_empty(),
                "never looked: {text}"
            );
            assert!(fake.prompts.lock().unwrap().is_empty(), "typed over {text}");
            assert!(fake.keys.lock().unwrap().is_empty(), "touched {text}");
        }))
        .await;
    }

    /// #2822: what the box holds right before the keys decides: other text by then is kept.
    #[tokio::test]
    async fn a_word_typed_beside_the_left_over_between_the_two_looks_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", false)).await;
        *fake.screen.lock().unwrap() = box_holding("8;3R");
        // The screen of a read is taken as it is asked for.
        *fake.delay.lock().unwrap() = 400;
        let look = crate::stuck::box_to_type(&host.cfg.mux, "w:1", "claude");
        let person = async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            *fake.screen.lock().unwrap() = box_holding("8;3R wait");
        };
        let (held, ()) = tokio::join!(look, person);
        assert!(matches!(held, Ok(Some(InBox::Text(t))) if t == "8;3Rwait"));
        assert!(fake.keys.lock().unwrap().is_empty(), "touched");
    }

    /// #2822: nothing is taken out of the box of an agent in a turn, and nothing is typed there.
    #[tokio::test]
    async fn the_left_over_in_the_box_of_a_working_agent_is_left() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", false)).await;
        *fake.screen.lock().unwrap() =
            box_holding("8;3R").replace("? for shortcuts", "esc to interrupt");
        let held = crate::stuck::box_to_type(&host.cfg.mux, "w:1", "claude").await;
        assert!(matches!(held, Ok(Some(InBox::Text(_)))));
        assert!(fake.keys.lock().unwrap().is_empty(), "touched");
    }

    /// #2822: a box that is not empty after the keys gets no ring, and no more keys in that try.
    #[tokio::test]
    async fn a_box_the_keys_did_not_empty_is_not_typed_into() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", false)).await;
        *fake.screen.lock().unwrap() = box_holding("8;3R");
        *fake.deaf.lock().unwrap() = true;
        let held = crate::stuck::box_to_type(&host.cfg.mux, "w:1", "claude").await;
        assert!(matches!(held, Ok(Some(InBox::Text(_)))));
        let keys = fake.keys.lock().unwrap().clone();
        assert_eq!(keys, [("w:1".to_string(), json!(vec!["backspace"; 4]))]);
    }

    /// #3045: the same words as a person's draft are held as a draft, not as a dialog.
    #[tokio::test]
    async fn a_draft_that_begins_with_a_version_is_held_as_a_draft() {
        let dir = tempfile::tempdir().unwrap();
        let typed = |_: &str| "0.1.14 is cut, push PR 1".to_string();
        let (host, fake) = told_with_a_box(dir.path(), false, typed).await;
        for _ in 0..4 {
            tokio::time::sleep(RETRY_AFTER + Duration::from_millis(100)).await;
            host.wake.notify_one();
        }
        assert!(until(|| !stalled(&host).is_empty()).await, "no alert");
        assert!(fake.prompts.lock().unwrap().is_empty(), "typed over it");
        let told = stalled(&host);
        assert!(told[0].contains("holds unsent text since "), "{}", told[0]);
    }

    /// A person's words after our own unsent doorbell are still theirs.
    #[tokio::test]
    async fn words_typed_after_our_ring_hold_the_next_one() {
        let dir = tempfile::tempdir().unwrap();
        let typed = |id: &str| format!("[fleet lead→a] OK r#1: go (ack {id}) wait");
        let (_host, fake) = told_with_a_box(dir.path(), false, typed).await;
        tokio::time::sleep(RETRY_AFTER * 2).await;
        assert!(fake.prompts.lock().unwrap().is_empty(), "typed over it");
    }

    /// #2566: with nobody above it, the held box is put before the operator, never as a tell
    /// into that box, and leaves the Inbox once the box is free.
    #[tokio::test]
    async fn a_held_coordinator_is_put_before_the_operator_until_its_box_is_free() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake) = told_with_a_box(dir.path(), true, |_| "half a thought".into()).await;
        let inbox = || host.view().unwrap().state.inbox();
        for _ in 0..4 {
            tokio::time::sleep(RETRY_AFTER + Duration::from_millis(100)).await;
            host.wake.notify_one();
        }
        assert!(
            until(|| !inbox().is_empty()).await,
            "nothing for the operator"
        );
        let cards = inbox();
        assert_eq!(cards.len(), 1);
        let card = &cards[0].ask;
        assert!(
            card.question.contains("holds unsent text since "),
            "{}",
            card.question
        );
        assert!(card.question.contains("Waiting: 1."), "{}", card.question);
        assert!(!format!("{card:?}").contains("half"), "{card:?}");
        assert!(stalled(&host).is_empty(), "told into the held box");
        assert!(fake.prompts.lock().unwrap().is_empty(), "typed over it");

        *fake.screen.lock().unwrap() = box_holding("");
        for _ in 0..3 {
            tokio::time::sleep(RETRY_AFTER + Duration::from_millis(100)).await;
            host.wake.notify_one();
        }
        assert!(until(|| inbox().is_empty()).await, "the card stays");
        assert!(until(|| !fake.prompts.lock().unwrap().is_empty()).await);
    }

    /// #2566: the card speaks of waiting tells: once they are read it leaves, whatever still
    /// stands in the box.
    #[tokio::test]
    async fn the_card_of_a_held_box_leaves_when_no_tell_waits() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake) = told_with_a_box(dir.path(), true, |_| "half a thought".into()).await;
        let inbox = || host.view().unwrap().state.inbox();
        for _ in 0..4 {
            tokio::time::sleep(RETRY_AFTER + Duration::from_millis(100)).await;
            host.wake.notify_one();
        }
        assert!(until(|| !inbox().is_empty()).await, "no card");
        let told: Vec<String> = host.view().unwrap().state.mail.keys().cloned().collect();
        for id in told {
            let by = Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/a".into(),
            };
            let read = Envelope::new(by, "p", Known::MsgRead(crate::event::MsgRead {})).re(&id);
            host.replica
                .lock()
                .unwrap()
                .append(&read.into_event())
                .unwrap();
        }
        for _ in 0..3 {
            tokio::time::sleep(RETRY_AFTER + Duration::from_millis(100)).await;
            host.wake.notify_one();
        }
        assert!(until(|| inbox().is_empty()).await, "the card stays");
    }

    /// #2566: a host just started has listed no pane yet, which proves none gone.
    #[tokio::test]
    async fn a_card_stays_until_the_panes_have_been_listed() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", false)).await;
        // To an agent no pane runs, so that only the listing decides.
        let mut tell = tell("OK");
        if let Known::MsgSent(m) = &mut tell.body {
            m.to = "agent:h/s/ghost".into();
        }
        let card = host.presence(Known::AskRaised(crate::event::AskRaised {
            goal_yes: None,
            addressee: None,
            passes: vec![],
            merge_yes: None,
            builds: None,
            note_options: vec![],
            not_urgent: false,
            rule: None,
            why: None,
            lead: None,
            reference: None,
            question: "held".into(),
            options: Vec::new(),
            recommendation: None,
            context: None,
            cause: Some(format!("box:agent:h/s/ghost@{}", host.cfg.host)),
        }));
        for e in [tell.into_event(), card.into_event()] {
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        let inbox = || host.view().unwrap().state.inbox();
        assert_eq!(inbox().len(), 1, "the card of the test");
        tokio::spawn(host.clone().delivery_loop());
        for _ in 0..2 {
            host.wake.notify_one();
            tokio::time::sleep(RETRY_AFTER + Duration::from_millis(100)).await;
        }
        assert_eq!(inbox().len(), 1, "taken away before any list of panes");
        host.inventory().await.unwrap();
        for _ in 0..3 {
            tokio::time::sleep(RETRY_AFTER + Duration::from_millis(100)).await;
            host.wake.notify_one();
        }
        assert!(until(|| inbox().is_empty()).await, "the card stays");
    }

    /// #2617: a line typed into the list of sessions starts another session.
    #[tokio::test]
    async fn a_tell_waits_while_the_pane_shows_the_list_of_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake) = told_with_a_box(dir.path(), false, |_| String::new()).await;
        // The list is up before the loop first runs.
        let rule = "─".repeat(20);
        *fake.screen.lock().unwrap() = format!(
            "  Needs input\n\n  Working\n\n  Completed\n\n{rule}\n❯ \x1b[2mdescribe a task\x1b[0m\n{rule}\n"
        );
        for _ in 0..4 {
            host.wake.notify_one();
            tokio::time::sleep(RETRY_AFTER + Duration::from_millis(100)).await;
        }
        assert!(
            fake.prompts.lock().unwrap().is_empty(),
            "typed into the list"
        );
        let told = stalled(&host);
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].contains("list of sessions"), "{}", told[0]);

        *fake.screen.lock().unwrap() = box_holding("");
        for _ in 0..3 {
            tokio::time::sleep(RETRY_AFTER + Duration::from_millis(100)).await;
            host.wake.notify_one();
        }
        assert!(until(|| !fake.prompts.lock().unwrap().is_empty()).await);
    }

    /// The styled read right before the typing fails: nothing is typed unseen.
    #[tokio::test]
    async fn a_box_that_cannot_be_read_is_not_typed_into() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", false)).await;
        caught_up(&host, &fake, ("idle", AgentState::Idle)).await;
        *fake.unstyled.lock().unwrap() = true;
        send_one(&host);
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        tokio::time::sleep(RETRY_AFTER * 2).await;
        assert!(fake.prompts.lock().unwrap().is_empty(), "typed unseen");
        *fake.unstyled.lock().unwrap() = false;
        for _ in 0..3 {
            tokio::time::sleep(RETRY_AFTER + Duration::from_millis(100)).await;
            host.wake.notify_one();
        }
        assert!(until(|| !fake.prompts.lock().unwrap().is_empty()).await);
    }

    fn send_one(host: &Host) {
        for e in [coordinator_role("agent:h/s/lead"), tell("OK")] {
            host.replica
                .lock()
                .unwrap()
                .append(&e.into_event())
                .unwrap();
        }
    }

    /// #1223: once the screen is clear the held time starts over, so a later dialog is not
    /// charged with the first one's.
    #[tokio::test]
    async fn a_cleared_dialog_resets_the_held_time() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", false)).await;
        // The watcher reads an idle agent's screen too, and under load only now: its failed read
        // came within the same moment as the ring's, and was counted with it (#1675).
        caught_up(&host, &fake, ("idle", AgentState::Idle)).await;
        *fake.unreadable.lock().unwrap() = true;
        // A readable screen then types nothing that lands, so the ring stays to be rung.
        *fake.refuse.lock().unwrap() = true;
        let implementer = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/lead".into(),
            },
            "p",
            Known::AgentRole(AgentRole {
                agent: "agent:h/s/a".into(),
                level: Some(Level::Implementer),
                lead: Some("agent:h/s/lead".into()),
                domain: None,
            }),
        );
        for e in [coordinator_role("agent:h/s/lead"), implementer, tell("OK")] {
            host.replica
                .lock()
                .unwrap()
                .append(&e.into_event())
                .unwrap();
        }
        tokio::spawn(host.clone().delivery_loop());
        let alerted =
            || {
                host.replica.lock().unwrap().all().unwrap().iter().any(
                    |e| matches!(&e.body, Body::Known(Known::MsgSent(m)) if m.kind == "STALLED"),
                )
            };
        // Each step waits until the loop has seen the screen as it then was: a slow answer to a
        // fixed sleep left the readable screen unseen, and the held time rightly ran on (#1675).
        let errors = || host.stats().herdr_errors;
        let next_pass = async || {
            tokio::time::sleep(RETRY_AFTER).await;
            host.wake.notify_one();
        };
        let before = errors();
        host.wake.notify_one();
        assert!(
            until(|| errors() > before).await,
            "held by the first dialog"
        );
        *fake.unreadable.lock().unwrap() = false;
        next_pass().await;
        assert!(
            until(|| !fake.prompts.lock().unwrap().is_empty()).await,
            "typed, so the screen was read clear"
        );
        let before = errors();
        *fake.unreadable.lock().unwrap() = true;
        next_pass().await;
        assert!(
            until(|| errors() > before).await,
            "held by the second dialog"
        );
        // The pass that counted the second hold sends its alert, if any, right after.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!alerted(), "held only since the second dialog");
    }

    /// `a`, idle with `screen` up and a tell for it, under its implementer's lead; `wait`: it
    /// declared one; `tool`: what its program said it asks for.
    async fn told_at_a_form(
        dir: &std::path::Path,
        screen: &str,
        wait: bool,
        tool: &str,
    ) -> (Arc<Host>, Arc<FakeHerdr>) {
        let (host, fake, _) = fake_host(dir, "idle", "claude", ("> ", true)).await;
        caught_up(&host, &fake, ("idle", AgentState::Idle)).await;
        *fake.screen.lock().unwrap() = screen.into();
        let role = |agent: &str, level, lead: Option<&str>| {
            let role = Known::AgentRole(AgentRole {
                agent: agent.into(),
                level: Some(level),
                lead: lead.map(Into::into),
                domain: None,
            });
            let by = Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/lead".into(),
            };
            Envelope::new(by, "p", role)
        };
        let by_a = |body| {
            let by = Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/a".into(),
            };
            Envelope::new(by, "p", body)
        };
        let mut events = vec![
            coordinator_role("agent:h/s/lead"),
            role("agent:h/s/a", Level::Implementer, Some("agent:h/s/lead")),
        ];
        if wait {
            events.push(by_a(Known::BlockerRaised(crate::event::BlockerRaised {
                agent: None,
                what: "the person's answers".into(),
                owner: None,
                unblocks_when: None,
                wake_at: None,
                pid: None,
                started: None,
            })));
        }
        events.push(by_a(Known::AgentSignal(crate::event::AgentSignal {
            agent: "agent:h/s/a".into(),
            program: "claude".into(),
            signal: "asked".into(),
            detail: Some(tool.into()),
        })));
        events.push(tell("OK"));
        for e in events {
            host.replica
                .lock()
                .unwrap()
                .append(&e.into_event())
                .unwrap();
        }
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        // Past `HELD_ALERT`, over several tries.
        for _ in 0..3 {
            tokio::time::sleep(RETRY_AFTER + Duration::from_millis(100)).await;
            host.wake.notify_one();
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        (host, fake)
    }

    const FORM: &str = "Which base?\n  1. main\n  2. dev\n❯ Submit\n\n\
                        Enter to select · ↑/↓ to navigate · Esc to cancel";

    /// #3035: nobody is alarmed, and the tell goes once the form closes.
    #[tokio::test]
    async fn a_question_form_under_a_declared_wait_holds_the_tell_with_no_alarm() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake) = told_at_a_form(dir.path(), FORM, true, "AskUserQuestion").await;
        assert!(stalled(&host).is_empty(), "{:?}", stalled(&host));
        assert!(!types(&host).contains(&"ask.raised".to_string()));
        assert!(fake.prompts.lock().unwrap().is_empty(), "typed into it");
        assert!(fake.keys.lock().unwrap().is_empty(), "keys sent to it");
        assert!(!types(&host).contains(&"msg.delivered".to_string()));
        *fake.screen.lock().unwrap() = "> ".into();
        tokio::time::sleep(RETRY_AFTER).await;
        host.wake.notify_one();
        assert!(until(|| !fake.prompts.lock().unwrap().is_empty()).await);
        assert_eq!(fake.prompts.lock().unwrap().len(), 1);
    }

    /// #3035: the form's age is no part of what follows it: one bad read alarms nobody, and a
    /// permission prompt is told of after its own time.
    #[tokio::test]
    async fn what_follows_a_long_question_form_is_timed_from_its_own_start() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake) = told_at_a_form(dir.path(), FORM, true, "AskUserQuestion").await;
        let errors = || host.stats().herdr_errors;
        let reads = || fake.reads.lock().unwrap().len();
        // A try is due, so the wake makes one.
        tokio::time::sleep(RETRY_AFTER).await;
        let before = errors();
        *fake.unreadable.lock().unwrap() = true;
        host.wake.notify_one();
        assert!(until(|| errors() > before).await, "not read");
        *fake.unreadable.lock().unwrap() = false;
        // The next try is due a wait later; the read it makes sees the form again.
        tokio::time::sleep(RETRY_AFTER + Duration::from_millis(100)).await;
        let seen = reads();
        host.wake.notify_one();
        assert!(until(|| reads() > seen).await, "not read again");
        assert!(stalled(&host).is_empty(), "one read: {:?}", stalled(&host));
        // The form again, read by a pass of its own; only then the prompt goes up.
        tokio::time::sleep(RETRY_AFTER + Duration::from_millis(100)).await;
        let seen = reads();
        host.wake.notify_one();
        assert!(until(|| reads() > seen).await, "form not read");
        *fake.screen.lock().unwrap() =
            "Allow this command?\n❯ 1. Yes\n  2. No\n\nEsc to cancel · Tab to amend".into();
        // A try is due: a pass reads the prompt, and only then is nothing rung at once.
        tokio::time::sleep(RETRY_AFTER + Duration::from_millis(100)).await;
        let seen = reads();
        host.wake.notify_one();
        assert!(until(|| reads() > seen).await, "prompt not read");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(stalled(&host).is_empty(), "at once: {:?}", stalled(&host));
        for _ in 0..3 {
            tokio::time::sleep(RETRY_AFTER + Duration::from_millis(100)).await;
            host.wake.notify_one();
        }
        assert!(until(|| !stalled(&host).is_empty()).await, "no alert");
        let told = stalled(&host);
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].contains("held 0m: dialog open"), "{}", told[0]);
    }

    /// #3035: without the wait, or at a permission prompt, the lead hears as ever.
    #[tokio::test]
    async fn a_form_with_no_wait_and_a_permission_prompt_alarm_as_ever() {
        const PERMISSION: &str =
            "Allow this command?\n❯ 1. Yes\n  2. No\n\nEsc to cancel · Tab to amend";
        for (screen, wait, tool) in [
            (FORM, false, "AskUserQuestion"),
            (PERMISSION, true, "Bash"),
            (PERMISSION, true, "AskUserQuestion"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (host, fake) = told_at_a_form(dir.path(), screen, wait, tool).await;
            let told = stalled(&host);
            assert_eq!(told.len(), 1, "{wait} {tool}: {told:?}");
            assert!(told[0].contains("dialog open"), "{}", told[0]);
            assert!(fake.prompts.lock().unwrap().is_empty(), "typed into it");
        }
    }

    async fn not_rung_over_a_dialog_until_it_closes(status: &str) {
        const QUESTION: &str = "Which base?\n❯ 1. main\n  2. dev\n  3. Type something.\n\nEnter to select · ↑/↓ to navigate · Esc to cancel";
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) =
            host_on_fake_prog(dir.path(), status, "OK", 0, "claude", (QUESTION, true)).await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert!(
            fake.prompts.lock().unwrap().is_empty(),
            "typed into a dialog"
        );
        assert!(
            fake.keys.lock().unwrap().is_empty(),
            "keys sent to a dialog"
        );
        assert!(!types(&host).contains(&"msg.delivered".to_string()));
        // The dialog closes: the ring is typed, once.
        *fake.screen.lock().unwrap() = "> ".into();
        tokio::time::sleep(RETRY_AFTER).await;
        host.wake.notify_one();
        assert!(until(|| !fake.prompts.lock().unwrap().is_empty()).await);
        assert_eq!(fake.prompts.lock().unwrap().len(), 1);
    }

    /// #2851: a permission dialog opens between the look for one and the typing, while the
    /// ring waits for the lock: no text and no Enter go into it.
    #[tokio::test]
    async fn a_dialog_that_opens_while_the_ring_waits_for_the_lock_gets_nothing() {
        const DIALOG: &str = "Allow this command?\n❯ 1. Yes\n  2. No\n\nEsc to cancel";
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        host.replica
            .lock()
            .unwrap()
            .append(&tell("OK").into_event())
            .unwrap();
        let lock = host.typing_lock().await;
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        assert!(until(|| !fake.reads.lock().unwrap().is_empty()).await);
        tokio::time::sleep(Duration::from_millis(300)).await;
        *fake.screen.lock().unwrap() = DIALOG.into();
        drop(lock);
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert!(
            fake.prompts.lock().unwrap().is_empty(),
            "typed into a dialog"
        );
        assert!(
            fake.keys.lock().unwrap().is_empty(),
            "keys sent to a dialog"
        );
        assert!(!types(&host).contains(&"msg.delivered".to_string()));
        // It closes: the ring is typed.
        *fake.screen.lock().unwrap() = "> ".into();
        tokio::time::sleep(RETRY_AFTER).await;
        host.wake.notify_one();
        assert!(until(|| !fake.prompts.lock().unwrap().is_empty()).await);
    }

    #[tokio::test]
    async fn a_queued_ring_that_never_shows_in_the_input_is_left_undelivered() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) =
            host_on_fake_prog(dir.path(), "working", "OK", 0, "claude", ("> ", false)).await;
        rung_and_checked(&fake).await;
        assert_eq!(fake.prompts.lock().unwrap().len(), 1, "it was typed once");
        assert!(!types(&host).contains(&"msg.delivered".to_string()));
    }

    #[tokio::test]
    async fn an_unseen_queued_ring_is_never_typed_twice_and_is_acked_once_seen() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) =
            host_on_fake_prog(dir.path(), "working", "OK", 0, "claude", ("> ", false)).await;
        rung_and_checked(&fake).await;
        assert_eq!(fake.prompts.lock().unwrap().len(), 1, "typed once");
        assert!(!types(&host).contains(&"msg.delivered".to_string()));
        // Past RETRY_AFTER, still unseen: no second typing.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(fake.prompts.lock().unwrap().len(), 1, "never typed twice");
        // The text turns up on the screen (a slow redraw): acknowledged without typing again.
        let typed = fake.prompts.lock().unwrap()[0].clone();
        *fake.screen.lock().unwrap() = format!("> {typed}");
        for _ in 0..200 {
            if types(&host).contains(&"msg.delivered".to_string()) {
                break;
            }
            // The loop looks again when woken, not only on its own 10 s tick.
            host.wake.notify_one();
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(types(&host).contains(&"msg.delivered".to_string()));
        assert_eq!(fake.prompts.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn an_unseen_queued_ring_is_not_typed_again_when_the_agent_turns_idle() {
        let dir = tempfile::tempdir().unwrap();
        let (_host, fake, _) =
            host_on_fake_prog(dir.path(), "working", "OK", 0, "claude", ("> ", false)).await;
        rung_and_checked(&fake).await;
        assert_eq!(fake.prompts.lock().unwrap().len(), 1);
        fake.set("idle").await;
        tokio::time::sleep(QUEUE_CHECK * 3).await;
        assert_eq!(
            fake.prompts.lock().unwrap().len(),
            1,
            "typed again after idle"
        );
    }

    #[tokio::test]
    async fn a_doorbell_in_a_devin_transcript_is_delivered_once_with_no_working_seen() {
        // herdr stays `working`, so no state change ever proves the ring: the screen does.
        let dir = tempfile::tempdir().unwrap();
        let idle = devin_screen(" ✓ Ran a.sh", "Ask Devin to build features");
        let (host, fake, _) =
            host_on_fake_prog(dir.path(), "working", "OK", 0, "devin", (&idle, true)).await;
        // This ring waits out the `working` that never comes.
        SHORT_SAW_WORKING.set(Some(Duration::from_secs(3)));
        host.program_screens(&host.view().unwrap().state).await;
        host.wake.notify_one();
        let delivered = || types(&host).contains(&"msg.delivered".to_string());
        let mut ok = false;
        for _ in 0..300 {
            if delivered() {
                ok = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(ok, "delivered off the transcript");
        assert_eq!(fake.prompts.lock().unwrap().len(), 1, "typed once");
    }

    /// #1563: the shipped bound.
    #[test]
    fn a_ring_waits_twenty_seconds_for_working() {
        assert_eq!(SAW_WORKING, Duration::from_secs(20));
    }

    /// #3346: what a host says of a refused or an unproven start reaches a coordinator at rest:
    /// `BLOCKED` rings at once, `UNBLOCKED` in the digest.
    #[tokio::test]
    async fn a_hosts_word_about_a_start_rings_a_lead_at_rest() {
        for kind in ["BLOCKED", "UNBLOCKED"] {
            let dir = tempfile::tempdir().unwrap();
            let config = dir.path().join("config");
            std::fs::create_dir_all(&config).unwrap();
            std::fs::write(config.join("fleet.toml"), "[tells]\ndigest_sec = 1\n").unwrap();
            let (host, fake, _) =
                fake_host_cfg(dir.path(), "idle", "claude", ("> ", true), Some(config)).await;
            append(&host, &coordinator_role("agent:h/s/a").into_event());
            let mut news = tell(kind);
            news.actor = Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            };
            let mut news = news.into_event();
            // Sent before the window: the first pass finds it over.
            let at = chrono::Utc::now() - chrono::Duration::seconds(5);
            news.ts = at;
            append(&host, &news);
            // A lone tell rings as itself, so a second one makes the digest.
            append(&host, &relay_to_coordinator("INFO", "went too", at));
            tokio::spawn(host.clone().delivery_loop());
            host.wake.notify_one();
            let rings = if kind == "BLOCKED" {
                kind
            } else {
                "TELL-DIGEST"
            };
            let rung = || {
                let prompts = fake.prompts.lock().unwrap();
                prompts.iter().any(|p| p.contains(rings))
            };
            assert!(until(rung).await, "{kind}: the coordinator was not rung");
            let held = digests(&host).iter().any(|d| d.closes.contains(&news.id));
            assert_eq!(held, kind == "UNBLOCKED", "{kind}: {:?}", digests(&host));
        }
    }

    #[tokio::test]
    async fn a_busy_agent_is_not_rung() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) =
            host_on_fake_prog(dir.path(), "working", "OK", 1, "devin", ("> ", true)).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(fake.prompts.lock().unwrap().is_empty());
        assert!(!types(&host).contains(&"msg.delivered".to_string()));
    }

    #[tokio::test]
    async fn a_busy_agent_that_cannot_queue_gets_the_tell_at_its_next_tool_call() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) =
            host_on_fake_prog(dir.path(), "working", "OK", 0, "devin", ("> ", true)).await;
        let mailbox = crate::client::Paths {
            dir: dir.path().into(),
        }
        .mailbox("w:1", "a");
        let posted = || std::fs::read_dir(&mailbox).is_ok_and(|d| d.count() > 0);
        assert!(until(posted).await, "posted to the pane's mailbox");
        assert!(fake.prompts.lock().unwrap().is_empty(), "never typed");
        assert_eq!(delivered_count(&host), 0, "not delivered until taken");
        // `hook mail` at the agent's next tool call takes it: that is the delivery.
        let got = take_mail(&mailbox).unwrap();
        assert!(
            got.contains("[fleet lead→a] OK x: hi") && got.contains("(ack "),
            "{got}"
        );
        assert!(take_mail(&mailbox).is_none(), "taken once");
        host.wake.notify_one();
        assert!(until(|| delivered_count(&host) == 1).await);
        tokio::time::sleep(Duration::from_millis(100)).await;
        host.wake.notify_one();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(delivered_count(&host), 1, "delivered once");
        assert!(take_mail(&mailbox).is_none(), "never posted again");
        assert!(fake.prompts.lock().unwrap().is_empty());
    }

    #[test]
    fn a_typed_ring_is_taken_only_when_idle_rung_working_and_its_prompt_named_it() {
        assert!(typed_taken(false, AgentState::Working, true));
        assert!(!typed_taken(true, AgentState::Working, true), "queued");
        assert!(!typed_taken(false, AgentState::Done, true), "no turn seen");
        assert!(
            !typed_taken(false, AgentState::Working, false),
            "no prompt proof"
        );
    }

    #[tokio::test]
    async fn only_a_prompt_naming_the_doorbell_after_the_ring_proves_it() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _, _) = fake_host(dir.path(), "idle", "claude", ("", false)).await;
        let prompt = |detail: Option<&str>| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: "agent:h/s/a".into(),
                },
                "p",
                Known::AgentSignal(crate::event::AgentSignal {
                    agent: "agent:h/s/a".into(),
                    program: "claude".into(),
                    signal: "prompt".into(),
                    detail: detail.map(Into::into),
                }),
            )
            .into_event()
        };
        let put = |e| host.replica.lock().unwrap().append(&e).unwrap();
        let (before, after) = (
            chrono::Utc::now() - chrono::Duration::seconds(5),
            chrono::Utc::now() + chrono::Duration::seconds(5),
        );
        let a = "agent:h/s/a";
        put(prompt(None)); // a person's own prompt
        assert!(
            !host.prompt_after(a, Some("claude"), before, "01ABC"),
            "names no doorbell"
        );
        put(prompt(Some("01OTHER")));
        assert!(
            !host.prompt_after(a, Some("claude"), before, "01ABC"),
            "another doorbell"
        );
        put(prompt(Some("01ABC")));
        assert!(host.prompt_after(a, Some("claude"), before, "01ABC"));
        assert!(
            !host.prompt_after(a, Some("claude"), after, "01ABC"),
            "only before the ring"
        );
        assert!(!host.prompt_after(a, None, before, "01ABC"), "no kind");
        assert!(
            !host.prompt_after(a, Some("devin"), before, "01ABC"),
            "another program"
        );
    }

    #[tokio::test]
    async fn a_mailbox_tell_not_taken_is_rung_once_the_agent_turns_idle() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) =
            host_on_fake_prog(dir.path(), "working", "OK", 0, "devin", ("> ", true)).await;
        let mailbox = crate::client::Paths {
            dir: dir.path().into(),
        }
        .mailbox("w:1", "a");
        assert!(until(|| std::fs::read_dir(&mailbox).is_ok_and(|d| d.count() > 0)).await);
        fake.set("idle").await;
        host.wake.notify_one();
        assert!(
            until(|| !fake.prompts.lock().unwrap().is_empty()).await,
            "rung"
        );
        assert!(take_mail(&mailbox).is_none(), "taken back from the mailbox");
        assert_eq!(fake.prompts.lock().unwrap().len(), 1);
    }

    fn mail_of(dir: &Path) -> PathBuf {
        crate::client::Paths { dir: dir.into() }.mailbox("w:1", "a")
    }

    fn has_mail(dir: &Path) -> bool {
        std::fs::read_dir(mail_of(dir)).is_ok_and(|d| d.count() > 0)
    }

    #[tokio::test]
    async fn a_retransmit_to_a_working_devin_goes_through_its_mailbox_once_per_step() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake) =
            host_with_delivered_prog(dir.path(), "working", 6, 1, false, "devin", true).await;
        assert!(
            until(|| has_mail(dir.path())).await,
            "the retransmit is posted"
        );
        assert!(take_mail(&mail_of(dir.path())).is_some());
        host.wake.notify_one();
        assert!(until(|| delivered_count(&host) == 2).await);
        // The mailbox file was read at a tool call: the ring is proven taken (#811).
        let last_taken = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .rev()
            .find_map(|e| match &e.body {
                Body::Known(Known::MsgDelivered(d)) => Some(d.taken),
                _ => None,
            });
        assert_eq!(last_taken, Some(true));
        for _ in 0..2 {
            host.wake.notify_one();
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        assert_eq!(delivered_count(&host), 2, "one delivery for the step");
        assert!(take_mail(&mail_of(dir.path())).is_none(), "posted once");
        assert!(fake.prompts.lock().unwrap().is_empty(), "never typed");
    }

    #[tokio::test]
    async fn a_mailbox_tell_is_taken_back_when_the_agent_blocks_or_reads_it() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) =
            host_on_fake_prog(dir.path(), "working", "OK", 0, "devin", ("> ", true)).await;
        assert!(until(|| has_mail(dir.path())).await);
        // Blocked on a dialog: taken back, nothing typed; working again, posted again.
        fake.set("blocked").await;
        host.wake.notify_one();
        assert!(until(|| !has_mail(dir.path())).await, "taken back");
        assert!(fake.prompts.lock().unwrap().is_empty() && delivered_count(&host) == 0);
        fake.set("working").await;
        host.wake.notify_one();
        assert!(until(|| has_mail(dir.path())).await, "posted again");
        // Read meanwhile (`agent-fleet read`): gone from the mailbox, never handed over.
        let id = host
            .view()
            .unwrap()
            .state
            .msgs()
            .keys()
            .next()
            .unwrap()
            .clone();
        let read = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/a".into(),
            },
            "p",
            Known::MsgRead(MsgRead {}),
        )
        .re(&id)
        .into_event();
        host.replica.lock().unwrap().append(&read).unwrap();
        host.wake.notify_one();
        assert!(until(|| !has_mail(dir.path())).await, "removed once read");
        assert_eq!(delivered_count(&host), 0);
    }

    #[tokio::test]
    async fn a_doorbell_a_previous_run_left_is_cleared_at_start() {
        let dir = tempfile::tempdir().unwrap();
        let stale = crate::client::Paths {
            dir: dir.path().into(),
        }
        .mailbox("w:9", "gone");
        std::fs::create_dir_all(&stale).unwrap();
        std::fs::write(stale.join("01OLD"), "old ring").unwrap();
        let (_host, _fake, _) =
            host_on_fake_prog(dir.path(), "idle", "OK", 0, "devin", ("> ", true)).await;
        assert!(until(|| !stale.join("01OLD").exists()).await);
    }

    #[tokio::test]
    async fn an_unread_tell_goes_back_to_its_sender_once_and_stays_queued() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host(dir.path(), "idle", "devin", ("> ", true)).await;
        let lead = json!({ "name": "lead", "agent": "claude", "agent_status": "idle" });
        host.agent_up("w:2", &lead).await;
        // The sender is in the fleet tree (a role chained to the root): the UNREAD letter may ring it.
        for (agent, level, lead) in [
            ("agent:h/s/lead", Level::DomainLead, Some("agent:h/s/root")),
            ("agent:h/s/root", Level::RootCoordinator, None),
        ] {
            host.replica
                .lock()
                .unwrap()
                .append(
                    &Envelope::new(
                        Actor {
                            kind: ActorKind::Agent,
                            id: agent.into(),
                        },
                        "p",
                        Known::AgentRole(AgentRole {
                            agent: agent.into(),
                            level: Some(level),
                            lead: lead.map(Into::into),
                            domain: None,
                        }),
                    )
                    .into_event(),
                )
                .unwrap();
        }
        let mut msg = tell("ASK").into_event();
        msg.ts -= chrono::Duration::minutes(11);
        host.replica.lock().unwrap().append(&msg).unwrap();
        // Delivered 11 min ago and still unread: the recipient had its 10 min.
        let mut delivered = host
            .presence(Known::MsgDelivered(MsgDelivered {
                to: "agent:h/s/a".into(),
                observed: AgentState::Idle,
                rung: None,
                attempts: Some(1),
                ack: true,
                session: None,
                taken: false,
            }))
            .re(&msg.id)
            .into_event();
        delivered.ts -= chrono::Duration::minutes(11);
        host.replica.lock().unwrap().append(&delivered).unwrap();
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        assert!(until(|| host.view().unwrap().state.escalated.contains(&msg.id)).await);
        for _ in 0..2 {
            host.wake.notify_one();
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        let v = host.view().unwrap();
        let letter = dead_letter_id(&[msg.id.clone(), crate::state::UNREAD.into()]);
        let back: Vec<&crate::state::Msg> = v
            .state
            .queued()
            .map(|(id, m)| (id, &m.msg))
            .filter(|(_, m)| m.kind == crate::state::UNREAD)
            .map(|(id, m)| {
                assert_eq!(id, &letter, "a stable id");
                m
            })
            .collect();
        assert_eq!(back.len(), 1, "once");
        assert_eq!(back[0].to, "agent:h/s/lead");
        assert!(
            v.state.msgs().contains_key(&msg.id) || v.state.unread().contains_key(&msg.id),
            "the tell stays queued"
        );
    }

    #[tokio::test]
    async fn hook_mail_hands_its_own_agent_its_mail_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let (_host, _fake, _) = fake_host(dir.path(), "working", "devin", ("> ", true)).await;
        let paths = crate::client::Paths {
            dir: dir.path().into(),
        };
        let post = |name: &str, id: &str| {
            post_mail(
                &paths.mailbox("w:1", name).join(id),
                &format!("ring for {name}"),
            )
            .unwrap()
        };
        let sock = dir.path().join("herdr.sock").to_string_lossy().to_string();
        let env = |extra: &'static [(&'static str, &'static str)]| {
            let sock = sock.clone();
            move |k: &str| {
                let base = [("HERDR_ENV", "1"), ("HERDR_PANE_ID", "w:1")];
                if k == "HERDR_SOCKET_PATH" {
                    return Some(sock.clone());
                }
                base.iter()
                    .chain(extra)
                    .rev()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| v.to_string())
            }
        };
        assert!(mail_hook(&paths, env(&[])).await.is_none(), "no mail");
        // The pane's previous agent's mail is not this one's (herdr names it `a`).
        post("b", "01B");
        assert!(mail_hook(&paths, env(&[])).await.is_none());
        post("a", "01A");
        assert!(
            mail_hook(&paths, env(&[("HERDR_ENV", "0")]))
                .await
                .is_none()
        );
        assert!(
            mail_hook(&paths, env(&[("CLAUDECODE", "1")]))
                .await
                .is_none()
        );
        let out: Value = serde_json::from_str(&mail_hook(&paths, env(&[])).await.unwrap()).unwrap();
        assert_eq!(out["hookSpecificOutput"]["hookEventName"], "PostToolUse");
        let text = out["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(
            text.contains("ring for a") && !text.contains("ring for b"),
            "{text}"
        );
        assert!(paths.mailbox("w:1", "b").join("01B").exists());
    }

    #[test]
    fn take_mail_hands_over_each_doorbell_once_oldest_first() {
        let dir = tempfile::tempdir().unwrap();
        let mailbox = dir.path().join("w_1");
        assert!(take_mail(&mailbox).is_none(), "no mailbox, no mail");
        std::fs::create_dir_all(&mailbox).unwrap();
        std::fs::write(mailbox.join("01B"), "second").unwrap();
        std::fs::write(mailbox.join("01A"), "first").unwrap();
        std::fs::write(mailbox.join(".01C.tmp"), "half written").unwrap();
        let got = take_mail(&mailbox).unwrap();
        assert!(got.contains("agent-fleet read"), "{got}");
        assert!(got.find("first").unwrap() < got.find("second").unwrap());
        assert!(!got.contains("half written"));
        assert!(take_mail(&mailbox).is_none());
    }

    #[tokio::test]
    async fn relayed_tells_to_a_busy_coordinator_are_rung_as_one_digest() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "working", "claude", ("> ", true)).await;
        let root = "agent:h/s/a";
        let role = coordinator_role(root).into_event();
        host.replica.lock().unwrap().append(&role).unwrap();
        let now = chrono::Utc::now();
        let mut ids = Vec::new();
        for (n, text) in ["first", "second", "third", "fourth", "fifth"]
            .into_iter()
            .enumerate()
        {
            let tell = relay_to_coordinator(
                "INFO",
                text,
                now - chrono::Duration::seconds(334 - n as i64),
            );
            ids.push(tell.id.clone());
            host.replica.lock().unwrap().append(&tell).unwrap();
        }
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        assert!(
            until(|| !fake.prompts.lock().unwrap().is_empty()).await,
            "the digest was rung"
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        let prompts = fake.prompts.lock().unwrap().clone();
        assert_eq!(prompts.len(), 1, "{prompts:?}");
        assert!(prompts[0].contains("TELL-DIGEST digest:"), "{prompts:?}");
        for (text, id) in ["first", "second", "third", "fourth", "fifth"]
            .into_iter()
            .zip(&ids)
        {
            assert!(prompts[0].contains(text), "{prompts:?}");
            assert!(prompts[0].contains(id), "{prompts:?}");
        }
        let digests: Vec<MsgSent> = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .into_iter()
            .filter_map(|e| match e.body {
                Body::Known(Known::MsgSent(m)) if m.kind == crate::state::TELL_DIGEST => Some(m),
                _ => None,
            })
            .collect();
        assert_eq!(digests.len(), 1, "{digests:?}");
        assert_eq!(digests[0].closes, ids);
    }

    /// `e`, written here while the hub was away and refused on the replay: out of what this
    /// host folds, for good, also when the same event is written again.
    fn refused_before(host: &Host, e: &Event) {
        let replica = host.replica.lock().unwrap();
        assert!(replica.append_local(e).unwrap());
        let refused = crate::store::Standing::Refused {
            status: 409,
            why: "test".into(),
        };
        assert!(replica.advance(&e.id, refused).unwrap());
    }

    /// The texts of the digests this host wrote and folds.
    fn digests(host: &Host) -> Vec<MsgSent> {
        let view = host.view().unwrap();
        let log = host.replica.lock().unwrap().all().unwrap();
        log.into_iter()
            .filter(|e| view.state.mail.contains_key(&e.id))
            .filter_map(|e| match e.body {
                Body::Known(Known::MsgSent(m)) if m.kind == crate::state::TELL_DIGEST => Some(m),
                _ => None,
            })
            .collect()
    }

    /// The coordinator on `h`, and tells to it appended to the log this host folds.
    async fn root_host(dir: &Path) -> (Arc<Host>, Arc<FakeHerdr>) {
        let (host, fake, _) = fake_host(dir, "working", "claude", ("> ", true)).await;
        append(&host, &coordinator_role("agent:h/s/a").into_event());
        (host, fake)
    }

    fn append(host: &Host, e: &Event) {
        assert!(host.replica.lock().unwrap().append(e).unwrap());
    }

    /// Two tells to the coordinator, sent `secs` ago.
    fn two_old(host: &Host, text: &str, secs: i64) -> [String; 2] {
        [secs, secs - 1].map(|secs| {
            let at = chrono::Utc::now() - chrono::Duration::seconds(secs);
            let e = relay_to_coordinator("INFO", &format!("{text} {secs}"), at);
            append(host, &e);
            e.id
        })
    }

    /// Starts the loop, and once it held what is there sends two more: they go out together.
    async fn the_new_ones_go_out(host: &Arc<Host>) {
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let new = two_old(host, "new", 340);
        host.wake.notify_one();
        let went = until(|| digests(host).iter().any(|d| d.closes == new)).await;
        assert!(went, "the new ones go out: {:?}", digests(host));
    }

    /// #2972: the hub refused a digest that was written here while it was away. The same set
    /// is the same event, so it never folds; it stops no later digest, and its tells ring.
    #[tokio::test]
    async fn a_digest_that_never_folds_does_not_stop_the_next_one() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake) = root_host(dir.path()).await;
        let ids = two_old(&host, "stuck", 400);
        let mut lost = host.presence(Known::MsgSent(MsgSent {
            answer_by: None,
            to: "coordinator".into(),
            kind: crate::state::TELL_DIGEST.into(),
            reference: "digest".into(),
            text: "lost".into(),
            closes: ids.to_vec(),
            group: None,
        }));
        lost.id = dead_letter_id(&ids);
        refused_before(&host, &lost.into_event());
        the_new_ones_go_out(&host).await;
        let rang = until(|| {
            host.wake.notify_one();
            let prompts = fake.prompts.lock().unwrap();
            prompts.iter().any(|p| p.contains("stuck"))
        });
        assert!(rang.await, "{:?}", fake.prompts.lock().unwrap());
        let twice = |d: &MsgSent| ids.iter().any(|id| d.closes.contains(id));
        assert!(!digests(&host).iter().any(twice), "in no second digest");
    }

    /// #2972: with the hub away the digest is spooled and folds here at once: its tells are
    /// in no second digest, and none rings as itself once `HANDED_WAIT` is over.
    #[tokio::test]
    async fn a_digest_written_while_the_hub_is_away_is_rung_once() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake) = root_host(dir.path()).await;
        let ids = two_old(&host, "relayed", 400);
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        assert!(until(|| !fake.prompts.lock().unwrap().is_empty()).await);
        let over = Instant::now() + HANDED_WAIT * 2 + Duration::from_millis(500);
        while Instant::now() < over {
            host.wake.notify_one();
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let prompts = fake.prompts.lock().unwrap().clone();
        assert_eq!(prompts.len(), 1, "{prompts:?}");
        assert!(prompts[0].contains("TELL-DIGEST"), "{prompts:?}");
        let went: Vec<_> = digests(&host).into_iter().map(|d| d.closes).collect();
        assert_eq!(went, [ids.to_vec()]);
    }

    /// As `root_host`, with a digest window of one second.
    async fn root_host_short(dir: &Path) -> (Arc<Host>, Arc<FakeHerdr>) {
        let config = dir.join("config");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join("fleet.toml"), "[tells]\ndigest_sec = 1\n").unwrap();
        let (host, fake, _) =
            fake_host_cfg(dir, "working", "claude", ("> ", true), Some(config)).await;
        append(&host, &coordinator_role("agent:h/s/a").into_event());
        (host, fake)
    }

    /// The one `UNREAD` its sender gets for a tell sent `secs` ago to a coordinator idle for
    /// 20 min, with a digest window of 1200 s. `rung`: it was rung then, and not read.
    async fn unread_notice(secs: i64, rung: bool) -> String {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join("fleet.toml"), "[tells]\ndigest_sec = 1200\n").unwrap();
        let screen = ("> ", true);
        let (host, _fake, _) =
            fake_host_cfg(dir.path(), "idle", "claude", screen, Some(config)).await;
        let root = "agent:h/s/a";
        append(&host, &coordinator_role(root).into_event());
        let worker = json!({ "name": "worker", "agent": "claude", "agent_status": "working" });
        host.agent_up("w:2", &worker).await;
        let role = Known::AgentRole(AgentRole {
            agent: "agent:h/s/worker".into(),
            level: Some(Level::Implementer),
            lead: Some(root.into()),
            domain: None,
        });
        let mut role = host.presence(role).into_event();
        role.actor = Actor {
            kind: ActorKind::Agent,
            id: root.into(),
        };
        append(&host, &role);
        let now = chrono::Utc::now();
        for (mins, state) in [(30, AgentState::Working), (20, AgentState::Idle)] {
            let mut e = host
                .presence(Known::AgentState(crate::event::AgentStateChanged {
                    agent: root.into(),
                    state,
                    session: None,
                    bg_job: None,
                }))
                .into_event();
            e.ts = now - chrono::Duration::minutes(mins);
            append(&host, &e);
        }
        let at = now - chrono::Duration::seconds(secs);
        let tell = relay_to_coordinator("REVIEW", "look at it", at);
        append(&host, &tell);
        if rung {
            let rang = Known::MsgDelivered(MsgDelivered {
                to: root.into(),
                observed: AgentState::Idle,
                rung: None,
                attempts: Some(1),
                ack: true,
                session: None,
                taken: false,
            });
            let mut rang = host.presence(rang).re(&tell.id).into_event();
            rang.ts = at;
            append(&host, &rang);
        }
        let since = host.view().unwrap().state.agents[root].since;
        assert!(since < now - chrono::Duration::minutes(15), "idle: {since}");
        tokio::spawn(host.clone().delivery_loop());
        let notices = || -> Vec<String> {
            host.wake.notify_one();
            let view = host.view().unwrap();
            let mail = view.state.mail.values().map(|m| &m.msg);
            mail.filter(|m| m.kind == crate::state::UNREAD)
                .map(|m| m.text.clone())
                .collect()
        };
        assert!(until(|| !notices().is_empty()).await, "it goes back");
        tokio::time::sleep(Duration::from_millis(300)).await;
        let got = notices();
        assert_eq!(got.len(), 1, "once: {got:?}");
        got[0].clone()
    }

    /// #2972: the sender reads that its tell waits for the digest, and how long the window is.
    #[tokio::test]
    async fn an_unread_notice_of_a_held_tell_names_the_digest_and_its_window() {
        // It turns 10 min old while the loop runs.
        let text = unread_notice(599, false).await;
        let why = "is idle (not rung: it goes in the coordinator's next digest, within 1200 s";
        assert!(text.contains(why), "{text}");
    }

    /// #2972: the same at the first pass of a host that has just started.
    #[tokio::test]
    async fn an_unread_notice_names_the_digest_at_the_first_pass_too() {
        let text = unread_notice(660, false).await;
        let why = "is idle (not rung: it goes in the coordinator's next digest, within 1200 s";
        assert!(text.contains(why), "{text}");
    }

    #[tokio::test]
    async fn an_unread_notice_of_a_tell_that_was_rung_says_no_word_of_a_digest() {
        let text = unread_notice(660, true).await;
        assert!(text.contains("is idle and has not read it"), "{text}");
        assert!(!text.contains("digest"), "{text}");
    }

    /// A digest of another tell in the log this host folds, dated `at`.
    fn digest_at(host: &Host, at: chrono::DateTime<chrono::Utc>) -> Event {
        let tell = relay_to_coordinator("INFO", "went before", at);
        append(host, &tell);
        let digest = MsgSent {
            answer_by: None,
            to: "coordinator".into(),
            kind: crate::state::TELL_DIGEST.into(),
            reference: "digest".into(),
            text: "earlier".into(),
            closes: vec![tell.id],
            group: None,
        };
        let mut e = host.presence(Known::MsgSent(digest)).into_event();
        e.ts = at;
        e
    }

    /// Six tells whose window is over go out in one digest, and none rings as itself.
    /// Two sent after it go in a second digest, a window later.
    async fn six_go_in_a_digest(host: &Arc<Host>, fake: &FakeHerdr) {
        let ids: Vec<String> = [420, 410, 400]
            .into_iter()
            .flat_map(|secs| two_old(host, "held", secs))
            .collect();
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        let went = until(|| digests(host).iter().any(|d| d.closes == ids)).await;
        assert!(went, "one digest of all six: {:?}", digests(host));
        assert!(until(|| !fake.prompts.lock().unwrap().is_empty()).await);
        tokio::time::sleep(Duration::from_millis(300)).await;
        let prompts = fake.prompts.lock().unwrap().clone();
        assert_eq!(prompts.len(), 1, "{prompts:?}");
        assert!(prompts[0].contains("TELL-DIGEST"), "{prompts:?}");
        let later = two_old(host, "later", 1);
        let went = until(|| {
            host.wake.notify_one();
            digests(host).iter().any(|d| d.closes == later)
        });
        assert!(went.await, "a second digest: {:?}", digests(host));
        let prompts = fake.prompts.lock().unwrap().clone();
        let alone = |p: &&String| !p.contains("TELL-DIGEST");
        assert_eq!(prompts.iter().find(alone), None, "none rings as itself");
    }

    /// #2972: a digest dated an hour ahead (a clock that was off) starts no window.
    #[tokio::test]
    async fn a_digest_dated_in_the_future_does_not_stop_the_next_one() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake) = root_host_short(dir.path()).await;
        let ahead = chrono::Utc::now() + chrono::Duration::hours(1);
        append(&host, &digest_at(&host, ahead));
        six_go_in_a_digest(&host, &fake).await;
    }

    /// #2972: the same for one the hub never took: it stands as local in this host's log.
    #[tokio::test]
    async fn a_digest_the_hub_never_took_does_not_stop_the_next_one() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake) = root_host_short(dir.path()).await;
        let ahead = chrono::Utc::now() + chrono::Duration::hours(1);
        let e = digest_at(&host, ahead);
        assert!(host.replica.lock().unwrap().append_local(&e).unwrap());
        six_go_in_a_digest(&host, &fake).await;
    }

    /// #2972: one the hub refused is not folded, so its date holds nothing.
    #[tokio::test]
    async fn a_refused_digest_dated_in_the_future_does_not_stop_the_next_one() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake) = root_host_short(dir.path()).await;
        let ahead = chrono::Utc::now() + chrono::Duration::hours(1);
        refused_before(&host, &digest_at(&host, ahead));
        let ids = two_old(&host, "new", 340);
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        let with = |d: &MsgSent| ids.iter().all(|id| d.closes.contains(id));
        let went = until(|| digests(&host).iter().any(with)).await;
        assert!(went, "{:?}", digests(&host));
    }

    /// #2972: the hub is away and the spool cannot be written, so no digest is, at any pass.
    /// The oldest tell rings as itself, once; it makes the coordinator read the others too.
    #[tokio::test]
    async fn the_oldest_rings_when_no_digest_can_be_written() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake) = root_host_short(dir.path()).await;
        let spool = dir.path().join("spool.jsonl");
        let _ = std::fs::remove_file(&spool);
        std::fs::create_dir(&spool).unwrap();
        for secs in [420, 410, 400] {
            two_old(&host, "held", secs);
        }
        tokio::spawn(host.clone().delivery_loop());
        let rang = || {
            host.wake.notify_one();
            !fake.prompts.lock().unwrap().is_empty()
        };
        assert!(until(rang).await, "a held tell rings as itself");
        tokio::time::sleep(Duration::from_millis(300)).await;
        let prompts = fake.prompts.lock().unwrap().clone();
        assert_eq!(prompts.len(), 1, "one ring for all: {prompts:?}");
        assert!(prompts[0].contains("held 420"), "{prompts:?}");
        assert!(digests(&host).is_empty());
    }

    /// #2972: the senders' clock is an hour ahead: the window by the tells' own dates is an hour
    /// too long, by the host's clock it is over. A digest that folds late and names the one that
    /// rang shows the rest; the tell itself is not typed again.
    #[tokio::test]
    async fn tells_dated_ahead_wait_one_window_and_the_one_that_rang_rings_once() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake) = root_host_short(dir.path()).await;
        let ids = two_old(&host, "ahead", -3600);
        tokio::spawn(host.clone().delivery_loop());
        let count = |n: usize| {
            host.wake.notify_one();
            fake.prompts.lock().unwrap().len() >= n
        };
        assert!(until(|| count(1)).await, "a held tell rings as itself");
        let first = fake.prompts.lock().unwrap()[0].clone();
        assert!(first.contains(&ids[0]), "{first}");
        let late = MsgSent {
            answer_by: None,
            to: "coordinator".into(),
            kind: crate::state::TELL_DIGEST.into(),
            reference: "digest".into(),
            text: "both".into(),
            closes: ids.to_vec(),
            group: None,
        };
        append(&host, &host.presence(Known::MsgSent(late)).into_event());
        assert!(until(|| count(2)).await, "the digest rings");
        until(|| count(3)).await;
        let prompts = fake.prompts.lock().unwrap().clone();
        assert_eq!(prompts.len(), 2, "{prompts:?}");
        assert!(prompts[1].contains("TELL-DIGEST"), "{prompts:?}");
    }

    /// #2972: a large window is a person's setting: it is kept.
    #[tokio::test]
    async fn a_large_digest_window_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake) = root_host_short(dir.path()).await;
        let config = dir.path().join("config/fleet.toml");
        std::fs::write(config, "[tells]\ndigest_sec = 3600\n").unwrap();
        two_old(&host, "held", 400);
        tokio::spawn(host.clone().delivery_loop());
        let rang = || {
            host.wake.notify_one();
            !fake.prompts.lock().unwrap().is_empty()
        };
        assert!(!until(rang).await, "{:?}", fake.prompts.lock().unwrap());
        assert!(digests(&host).is_empty());
    }

    /// #3068: the window ends while a pass looks at one tell after the other. Those held together
    /// are over together, so no younger one rings for the oldest.
    #[test]
    fn a_window_that_ends_between_two_looks_ends_for_all_at_the_next_pass() {
        let longest = Duration::from_secs(1);
        let looked = Instant::now();
        let first_held = looked.checked_sub(longest).unwrap() + Duration::from_millis(100);
        let day = |secs| DateTime::<Utc>::from_timestamp(secs, 0).unwrap();
        let held = || {
            let tells = [("oldest", day(1)), ("younger", day(2))];
            tells.into_iter().enumerate().map(move |(n, (id, since))| {
                // The first is looked at within the window, the second after it.
                std::thread::sleep(Duration::from_millis(200) * n as u32);
                (first_held, since, id.to_string())
            })
        };
        assert_eq!(oldest_over(held(), looked, longest), None);
        let next = looked + Duration::from_millis(100);
        let rings = oldest_over(held(), next, longest);
        assert_eq!(rings.as_deref(), Some("oldest"));
    }

    #[test]
    fn the_log_says_by_id_and_date_why_no_digest_came() {
        assert_eq!(window_text(3600), "3600 s ([tells] digest_sec)");
        let at = "2026-12-30T09:00:00Z".parse().unwrap();
        let why = |id: Option<&str>, unwritten| {
            no_digest_why(Some(&(at, id.map(str::to_string))), unwritten)
        };
        let began = "the window began with digest D1, dated 2026-12-30 09:00:00Z";
        assert_eq!(why(Some("D1"), None), began);
        let oldest = "the oldest tell held is dated 2026-12-30 09:00:00Z";
        assert_eq!(why(None, None), oldest);
        let unwritten = "digest D2 could not be written";
        assert_eq!(no_digest_why(None, Some("D2")), unwritten);
    }

    /// #2974: a letter seven days old that comes back rings for no tell of a sender that is gone.
    #[tokio::test]
    async fn a_letter_back_after_seven_days_rings_only_where_it_still_counts() {
        for up in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (host, fake) = root_host(dir.path()).await;
            if up {
                let e = host.presence(Known::AgentUp(crate::event::AgentUp {
                    agent: "agent:h/s/worker".into(),
                    host: "h".into(),
                    kind: None,
                    state: AgentState::Working,
                    pane: None,
                }));
                append(&host, &e.into_event());
            }
            let old = chrono::Utc::now() - chrono::Duration::days(7);
            let tell = relay_to_coordinator("REVIEW", "old one", old);
            append(&host, &tell);
            let now = chrono::Utc::now();
            let letters = host.view().unwrap().state.dead_letters("h", now);
            let (id, letter) = &letters[0];
            let mut e = host.presence(Known::MsgSent(letter.clone())).re(id);
            e.id = dead_letter_id(std::slice::from_ref(id));
            let mut e = e.into_event();
            e.ts = old + chrono::Duration::days(1);
            refused_before(&host, &e);
            host.take_back(&e).unwrap();
            assert_eq!(host.late_muted(&e.id), !up);
            tokio::spawn(host.clone().delivery_loop());
            let rang = || !fake.prompts.lock().unwrap().is_empty();
            for _ in 0..if up { 100 } else { 20 } {
                host.wake.notify_one();
                tokio::time::sleep(Duration::from_millis(50)).await;
                if rang() {
                    break;
                }
            }
            assert_eq!(rang(), up, "{:?}", fake.prompts.lock().unwrap());
            assert!(host.view().unwrap().state.mail.contains_key(&e.id));
        }
    }

    /// #2972: a tell whose dead letter never folds is dead at every pass.
    #[tokio::test]
    async fn a_dead_letter_that_never_folds_does_not_stop_the_digest() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake) = root_host(dir.path()).await;
        let now = chrono::Utc::now();
        // Rung twice at a lead that has become the coordinator.
        let text = format!("dead one {}", crate::state::REROUTED);
        let dead = relay_to_coordinator("REVIEW", &text, now - chrono::Duration::hours(3));
        append(&host, &dead);
        for mins in [170, 160] {
            let rung = Known::MsgDelivered(MsgDelivered {
                to: "agent:h/s/a".into(),
                observed: AgentState::Idle,
                rung: None,
                attempts: Some(1),
                ack: true,
                session: None,
                taken: false,
            });
            let mut rung = host.presence(rung).re(&dead.id).into_event();
            rung.ts = now - chrono::Duration::minutes(mins);
            append(&host, &rung);
        }
        let letters = host.view().unwrap().state.dead_letters("h", now);
        let [(id, letter)] = letters.as_slice() else {
            panic!("it is dead: {letters:?}");
        };
        let mut e = host.presence(Known::MsgSent(letter.clone())).re(id);
        e.id = dead_letter_id(std::slice::from_ref(id));
        let letter = e.id.clone();
        refused_before(&host, &e.into_event());
        the_new_ones_go_out(&host).await;
        for _ in 0..20 {
            host.wake.notify_one();
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let spool = std::fs::read_to_string(dir.path().join("spool.jsonl")).unwrap();
        let id = format!("\"id\":\"{letter}\"");
        let writes = spool.lines().filter(|l| l.contains(&id)).count();
        assert_eq!(writes, 1, "one write over all these passes");
    }

    #[test]
    fn a_letter_is_written_again_only_after_an_hour() {
        let (mut letters, t0) = (Letters::default(), Instant::now());
        assert!(letters.due("a", t0));
        letters.wrote("a".into(), t0);
        assert!(!letters.due("a", t0 + LETTER_AGAIN - Duration::from_secs(1)));
        assert!(letters.due("b", t0), "another one");
        assert!(letters.due("a", t0 + LETTER_AGAIN));
        letters.wrote("b".into(), t0 + LETTER_AGAIN);
        assert_eq!(letters.0.len(), 1, "an old one is forgotten");
    }

    #[tokio::test]
    async fn a_ready_relay_joins_the_coordinator_digest_after_the_window() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "working", "claude", ("> ", true)).await;
        let root = "agent:h/s/a";
        let role = coordinator_role(root).into_event();
        host.replica.lock().unwrap().append(&role).unwrap();
        let now = chrono::Utc::now();
        for (kind, text, age) in [("INFO", "calm", 334), ("READY", "ready for review", 0)] {
            let tell = relay_to_coordinator(kind, text, now - chrono::Duration::seconds(age));
            host.replica.lock().unwrap().append(&tell).unwrap();
        }
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        assert!(
            until(|| !fake.prompts.lock().unwrap().is_empty()).await,
            "the window flushed both tells"
        );
        let prompts = fake.prompts.lock().unwrap().clone();
        assert_eq!(prompts.len(), 1, "{prompts:?}");
        assert!(prompts[0].contains("TELL-DIGEST digest:"), "{prompts:?}");
        assert!(
            prompts[0].contains("calm") && prompts[0].contains("ready for review"),
            "{prompts:?}"
        );
    }

    /// #456: a MERGED to the root for a PR whose `merge.done` is logged is closed unrung.
    #[tokio::test]
    async fn a_merged_relay_the_log_already_has_is_closed_unrung() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let done = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::MergeDone(MergeDone {
                repo: "owner/repo".into(),
                pr: 1,
                sha: "abc".into(),
                commit: Some("m".into()),
                skip_review: None,
            }),
        )
        .into_event();
        let tell = relay_to_coordinator("MERGED", "merged", chrono::Utc::now());
        let id = tell.id.clone();
        for e in [coordinator_role("agent:h/s/a").into_event(), done, tell] {
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        assert!(until(|| delivered_count(&host) == 1).await);
        let closed = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .into_iter()
            .find_map(|e| match e.body {
                Body::Known(Known::MsgDelivered(d)) if e.re.as_deref() == Some(id.as_str()) => {
                    Some(d)
                }
                _ => None,
            });
        assert_eq!(closed.map(|d| (d.attempts, d.ack)), Some((Some(0), false)));
        assert!(fake.prompts.lock().unwrap().is_empty(), "never typed");
        let view = host.view().unwrap();
        assert!(view.state.unread().is_empty() && view.state.msgs().is_empty());
    }

    /// #456 (review of 39532c0): a MERGED rung before its merge.done is not rung again after it.
    #[tokio::test]
    async fn a_merged_rung_before_its_merge_done_is_not_rung_again_after_it() {
        for with_done in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
            let now = chrono::Utc::now();
            let tell = relay_to_coordinator("MERGED", "merged", now - chrono::Duration::hours(1));
            let mut rung = Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "p",
                Known::MsgDelivered(MsgDelivered {
                    to: "agent:h/s/a".into(),
                    observed: AgentState::Idle,
                    rung: None,
                    attempts: Some(1),
                    ack: true,
                    session: None,
                    taken: false,
                }),
            )
            .re(&tell.id)
            .into_event();
            rung.ts = now - chrono::Duration::minutes(6);
            let mut log = vec![coordinator_role("agent:h/s/a").into_event(), tell, rung];
            if with_done {
                log.push(
                    Envelope::new(
                        Actor {
                            kind: ActorKind::Host,
                            id: "host:h".into(),
                        },
                        "p",
                        Known::MergeDone(MergeDone {
                            repo: "owner/repo".into(),
                            pr: 1,
                            sha: "abc".into(),
                            commit: Some("m".into()),
                            skip_review: None,
                        }),
                    )
                    .into_event(),
                );
            }
            for e in &log {
                host.replica.lock().unwrap().append(e).unwrap();
            }
            tokio::spawn(host.clone().delivery_loop());
            host.wake.notify_one();
            if with_done {
                tokio::time::sleep(Duration::from_millis(500)).await;
                assert!(
                    fake.prompts.lock().unwrap().is_empty(),
                    "merge.done said it"
                );
            } else {
                assert!(
                    until(|| !fake.prompts.lock().unwrap().is_empty()).await,
                    "unread and unsaid: rung again"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_lone_forced_relay_waits_out_the_window_and_rings_as_itself() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "working", "claude", ("> ", true)).await;
        let root = "agent:h/s/a";
        let role = coordinator_role(root).into_event();
        host.replica.lock().unwrap().append(&role).unwrap();
        let tell = relay_to_coordinator(
            "DONE",
            "done [forced past 1 unread tell: ASK owner/repo#1 from agent:h/s/lead]",
            chrono::Utc::now() - chrono::Duration::seconds(334),
        );
        let id = tell.id.clone();
        host.replica.lock().unwrap().append(&tell).unwrap();
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        assert!(
            until(|| !fake.prompts.lock().unwrap().is_empty()).await,
            "the forced tell was rung after the window"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
        let prompts = fake.prompts.lock().unwrap().clone();
        assert_eq!(prompts.len(), 1, "{prompts:?}");
        assert!(
            prompts[0].contains("DONE owner/repo#1: done [forced past"),
            "{prompts:?}"
        );
        assert!(prompts[0].contains(&id), "{prompts:?}");
        assert!(
            !prompts[0].contains("TELL-DIGEST"),
            "a lone tell is never wrapped: {prompts:?}"
        );
        assert!(
            !host
                .replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .into_iter()
                .any(|e| matches!(e.body, Body::Known(Known::MsgSent(m)) if m.kind == crate::state::TELL_DIGEST)),
            "no digest written"
        );
    }

    /// A stand-in claude that notes each line it is typed and works for 1 s on each turn.
    const SHORT_TURN: &str = r#"#!/bin/bash
box() { printf '%s\n' '────────────────────' '❯ ' '────────────────────'; }
stty -echo; clear; box
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$(dirname "$0")/typed"
  # The bash of a Mac (3.2) refuses a fraction: it would take a long prompt line by line.
  pause=0.2; [ "${BASH_VERSINFO[0]}" -ge 4 ] || pause=1
  while IFS= read -r -t "$pause" more; do line=$more; done
  clear; printf '%s\n' "$line" '✻ Working… (esc to interrupt)'; box; sleep 1; clear; printf '%s\n' "$line"; box
done
"#;

    /// #1760: the process table takes 3 s to read and the turn is over in 1 s. The doorbell is
    /// typed once and counts as delivered.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_turn_shorter_than_a_read_of_the_process_table_is_rung_once() {
        if std::process::Command::new("tmux")
            .arg("-V")
            .output()
            .is_err()
        {
            assert!(
                std::env::var_os("AGENT_FLEET_REQUIRE_TMUX").is_none(),
                "tmux is missing under AGENT_FLEET_REQUIRE_TMUX"
            );
            eprintln!("tmux unavailable: skipped");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        // A host knows an agent by its process's name. Linux takes a script's from its file, macOS
        // from the interpreter as the `#!` line spells it (#1940), so that is named `claude` too.
        let claude = dir.path().join("claude");
        let shell = dir.path().join("sh").join("claude");
        std::fs::create_dir(dir.path().join("sh")).unwrap();
        std::os::unix::fs::symlink("/bin/bash", &shell).unwrap();
        let script = SHORT_TURN.replacen("/bin/bash", &shell.to_string_lossy(), 1);
        crate::write_script(&claude, &script);
        let run = dir.path().file_name().unwrap().to_string_lossy();
        let tmux = Arc::new(
            crate::mux::Tmux::new(&format!("d{}", run.trim_start_matches(".tmp")), "s").unwrap(),
        );
        let mux = crate::mux::Mux::Tmux(tmux.clone());
        // The test's own tmux server, gone with the test.
        let watch = crate::test_watch::Watch::new();
        watch.tmux_named(&format!("agent-fleet-d{}", run.trim_start_matches(".tmp")));
        watch.folder(dir.path());
        let cwd = dir.path().to_string_lossy().into_owned();
        let made = herdr_call(
            &mux,
            "workspace.create",
            json!({ "cwd": cwd, "label": "a", "focus": false }),
        )
        .await
        .unwrap();
        let pane = made["root_pane"]["pane_id"].as_str().unwrap().to_string();
        let start = json!({ "pane_id": pane, "kind": claude, "name": "a", "args": [],
            "timeout_ms": 60_000 });
        // The new window's shell takes a moment to be there.
        let started = loop {
            match herdr_call(&mux, "agent.start", start.clone()).await {
                Err(e) if format!("{e:#}").contains("agent_pane_busy") => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                started => break started.unwrap(),
            }
        };
        let ready = json!({ "target": pane, "until": ["idle"], "timeout_ms": 60_000 });
        herdr_call(&mux, "agent.wait", ready).await.unwrap();

        let cfg = Config {
            host: "h".into(),
            session: "s".into(),
            mux,
            replica: dir.path().join("replica.db"),
            data_dir: dir.path().to_path_buf(),
            repos: Vec::new(),
            checkouts: Default::default(),
            config_dir: None,
            locks: Vec::new(),
            heavy_root: None,
            lower: false,
            stall_min: 15,
            waiting_min: 10,
            stuck_act: false,
            scratch: None,
        };
        let client = Client::new(
            "http://127.0.0.1:1",
            "t".into(),
            dir.path().join("spool.jsonl"),
        );
        let replica = Store::open(&dir.path().join("replica.db")).unwrap();
        let host = Arc::new(Host::new(cfg, client, replica));
        let epoch = host.agent_up(&pane, &started["agent"]).await;
        host.watch_pane(pane.clone(), epoch);
        let mut sent = tell("ASK").into_event();
        sent.ts = chrono::Utc::now();
        host.replica.lock().unwrap().append(&sent).unwrap();
        // From here on a full read of the pane is slower than the whole turn.
        tmux.slow_table
            .store(3_000, std::sync::atomic::Ordering::Relaxed);
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();

        let typed = || {
            std::fs::read_to_string(dir.path().join("typed"))
                .unwrap_or_default()
                .lines()
                .filter(|l| l.contains(&sent.id))
                .count()
        };
        let delivered = || types(&host).iter().any(|t| t == "msg.delivered");
        for _ in 0..600 {
            if delivered() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(delivered(), "typed {} times", typed());
        assert_eq!(typed(), 1);
    }
}
