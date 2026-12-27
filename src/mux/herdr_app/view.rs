//! Herdr App behind `mux/view.rs`, to be read only. Core gives a terminal's screen as plain text,
//! with no colors, cursor or size, so it is read about once a second while the socket is open
//! and a frame is sent when it changed. Nothing is typed, resized or read back.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::time::{Interval, MissedTickBehavior, interval};

use super::HerdrApp;
use crate::mux::view::{Output, plain_frame};

/// The pause between two reads.
const EVERY: Duration = Duration::from_secs(1);
/// Reads that must fail in a row to end the view: one does while Core restarts.
const FAILED_READS: u8 = 3;
/// The smallest screen drawn: the reads name no size.
pub(crate) const SIZE: (u16, u16) = (80, 24);
const NOT_LISTED: &str = "Herdr App's core did not list its terminals on this machine";
/// What a key or a text meets.
const NO_TYPING: &str = "a Herdr App pane is only read here: type in the app";

#[derive(Clone)]
pub(crate) struct View {
    app: Arc<HerdrApp>,
    address: String,
    name: String,
}

impl View {
    /// The terminal `address` of Core at `socket`, when it is one of `instance`'s live ones and
    /// carries the agent's `name`.
    pub(crate) async fn find(
        socket: &Path,
        instance: &str,
        address: &str,
        name: &str,
    ) -> Result<View, String> {
        let view = View {
            app: Arc::new(HerdrApp::reader(socket, instance)),
            address: address.into(),
            name: name.into(),
        };
        let terms = view.app.inventory().await.map_err(|_| NOT_LISTED)?;
        view.still(&terms)?;
        Ok(view)
    }

    /// What the view's checks ask each second. A list that cannot be read says nothing: Core
    /// restarts, and the failed reads of the screen decide ([`FAILED_READS`]). Nothing is typed
    /// here, so no write rests on this answer.
    pub(crate) async fn occupied(&self) -> Result<(), String> {
        match self.app.inventory().await {
            Ok(terms) => self.still(&terms),
            Err(_) => Ok(()),
        }
    }

    pub(crate) async fn size(&self) -> Result<(u16, u16), String> {
        self.occupied().await.map(|()| SIZE)
    }

    /// The terminal is still there, live, and this agent's.
    fn still(&self, terms: &[Value]) -> Result<(), String> {
        let t = terms
            .iter()
            .find(|t| t["address"].as_str() == Some(&self.address))
            .filter(|t| t["state"].as_str() == Some("live"))
            .ok_or("the Herdr App terminal is closed")?;
        if t["labels"]["fleet.name"].as_str() != Some(&self.name) {
            return Err(format!(
                "its Herdr App terminal is not labelled {}",
                self.name
            ));
        }
        let kind = t["labels"]["fleet.kind"].as_str();
        if kind.is_none_or(str::is_empty) || t["labels"]["fleet.shell"] == "setup" {
            return Err("the agent left the pane".into());
        }
        Ok(())
    }

    pub(crate) fn stream(&self) -> Stream {
        let mut every = interval(EVERY);
        every.set_missed_tick_behavior(MissedTickBehavior::Delay);
        Stream {
            view: self.clone(),
            every,
            size: SIZE,
            shown: Vec::new(),
            failed: 0,
        }
    }

    pub(crate) fn typed(&self) -> Result<(), String> {
        Err(NO_TYPING.into())
    }
}

pub(crate) struct Stream {
    view: View,
    every: Interval,
    size: (u16, u16),
    shown: Vec<u8>,
    failed: u8,
}

impl Stream {
    /// Cancel safe: nothing is kept across an await but what the next read makes anew.
    pub(crate) async fn next(&mut self) -> Output {
        loop {
            self.every.tick().await;
            let Ok(screen) = self.view.app.screen(&self.view.address).await else {
                self.failed += 1;
                if self.failed >= FAILED_READS {
                    return Output::Gone("Herdr App's core could not read the terminal".into());
                }
                continue;
            };
            self.failed = 0;
            let lines: Vec<String> = screen
                .lines()
                .map(|l| l.chars().filter(|c| !c.is_control()).collect())
                .collect();
            if let Some(frame) = plain_frame(&lines, &mut self.size, &mut self.shown) {
                return Output::Frame(frame);
            }
        }
    }
}
