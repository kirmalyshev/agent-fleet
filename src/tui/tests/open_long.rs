//! The loop itself, open for longer than tokio's budget for one task lasts (#2901).

use super::inbox::*;
use super::*;
use tokio::task::coop::consume_budget;

/// Each of its reads and answers takes from the budget, as a read of a socket does.
struct Metered {
    hub: [Hub; 1],
    reads: std::cell::Cell<usize>,
}

impl Fleet for Metered {
    async fn snapshot(&self) -> Result<(State, Option<String>)> {
        consume_budget().await;
        self.reads.set(self.reads.get() + 1);
        self.hub[0].snapshot().await
    }
    async fn task(&self, _: &str, _: Known, _: Option<String>) -> Result<String> {
        unreachable!()
    }
    async fn tell(&self, _: &str, _: &str) -> Result<String> {
        unreachable!()
    }
    async fn answer(
        &self,
        ask: &str,
        press: &crate::client::Press,
    ) -> Result<Option<crate::client::Held>> {
        consume_budget().await;
        self.hub[0].answer(ask, press).await
    }
    fn cli(&self) -> Vec<String> {
        self.hub[0].cli()
    }
    fn instance(&self) -> &str {
        "demo"
    }
    async fn hub(&self) -> String {
        self.hub[0].hub().await
    }
    fn host(&self) -> String {
        "studio".into()
    }
}

#[tokio::test]
async fn an_answer_and_a_refresh_arrive_after_more_reads_than_the_budget_has() {
    const READS: usize = 300;
    let (_, hub) = started().await;
    let fleet = [Metered {
        hub,
        reads: Default::default(),
    }];
    // `r` reads at once; then the first question is opened, its first option sent.
    let typed = std::iter::repeat_n(KeyCode::Char('r'), READS).chain([
        KeyCode::Enter,
        KeyCode::Char('1'),
        KeyCode::Char('y'),
    ]);
    // Rounds with no key for the answer to go out, a read asked for after it, and the end.
    let mut typed = (typed.map(Some))
        .chain([None; 5])
        .chain([Some(KeyCode::Char('r')), None, None])
        .chain([Some(KeyCode::Esc), Some(KeyCode::Esc)]);
    let (mut before, mut sent) = (0, 0);
    let mut rounds = 0;
    let next = || {
        rounds += 1;
        if rounds == READS + 3 {
            before = fleet[0].reads.get();
        }
        if rounds == READS + 8 {
            sent = fleet[0].hub[0].got.lock().unwrap().len();
        }
        let ctrl_c = Key::Key(event::KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
        ));
        Ok(match typed.next() {
            Some(code) => code.map(|c| Key::Key(c.into())),
            None => Some(ctrl_c),
        })
    };
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    main_loop(&mut term, &fleet, 0, next).await.unwrap();
    assert_eq!(sent, 1, "the answer never reached the hub");
    assert!(before >= READS, "{before} reads, then none came back");
    assert!(fleet[0].reads.get() > before, "no refresh after the answer");
}
