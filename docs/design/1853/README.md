# Pictures of the #1853 step 1 proof (throwaway)

All data is invented. Seen only on an iPhone simulator and an Android emulator.

- `ios-*`: run 51700449901, every step passed (the runner's hub used tmux 3.6a).
- `android-*`: run 51725607745. Typing into a pane loses characters; the hub's typing alone and
  the board's ordinary text box, in the same run, lost none. Cyrillic was not typed on Android:
  the driver did not switch the keyboard's language.
- `*-results.json`: each step of those runs, with what the program in the pane read.

## Second Android round: an ordinary field types into the pane (run 51733876960)

`android-field-*`: Gboard told to make no suggestions; every step passed, 220 characters and
Cyrillic included. `android-field-stock-*`: Gboard as shipped; only Cyrillic failed. One run each,
emulator only. iOS was not run with the field.
