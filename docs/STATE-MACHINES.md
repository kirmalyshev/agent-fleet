# Explicit state machines

The rule is in [AGENTS.md](../AGENTS.md). The reference example is
[tests/state_machine_example.rs](../tests/state_machine_example.rs): a build that is queued,
building, broken or built. No product code uses it. Run it with
`cargo test --test state_machine_example`.

## When it applies

Something has three or more states, and you add it or change which states it has. Two states are
a `bool`. Flags that are independent of each other, where every combination is legal, stay
separate booleans. Existing code is not rewritten for this rule alone.

## The parts

| Rule | In the example |
|---|---|
| One value with named states | `enum State` |
| Data of one state lives on that state | `error` exists only in `Broken`, `commit` only in `Built` |
| One transition table | `next`: a `match` on `(state, event)` that ends in `_ => None` |
| Every writer checks the table | The field of `Build` is private to its module, so `apply` is the only writer |
| A refused move changes nothing | `apply` hands the event back; the caller reports it or drops it on purpose |
| A transition has no side effects | `next` is pure. Start a process or send a message after `apply` returns `Ok` |
| A late event is refused | Events carry `attempt`; the guards compare it with the state's |

State with more than one writer, such as a database column, keeps the one table, and each writer
asks it. A bulk write also names the source states in its condition.

The event fold (`State::apply`) reads a log that is already written, so there it refuses by
leaving the state as it is, or by recording the event as refused.

A state that a retry starts from, idle or reset included, keeps the last attempt and accepts only
a newer one. In the example `Queued` accepts any number only because nothing returns to it; a move
back to `Queued` would have to give it the last attempt.

A late event needs an attempt id only if a thing can be tried again. If every retry is a new
object, a final state already refuses the late event.

## Test it

Try every state with every event and compare with a list of the legal moves written in the test,
so a move added by accident fails. Add every new state and event to the test's lists: the
compiler does not ask for it. Add one test for a late event of an older attempt: the pair
looks legal, and only the id refuses it.
