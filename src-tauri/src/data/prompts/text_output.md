[text output]
How to put text on players' screens without showing it to the wrong player or dropping anyone. Each machine has its own screen memory; triggers and every shared action must still run identically on all machines (first-principles item #13).

Surfaces:
- Message lines 0..10 (`0x640B60 + 218 * line`, cursor `0x640B58`) are the chat ring: a chat or a game message scrolls them, so text pinned there is pushed up and repeated. Use them for messages that may scroll away, or redraw every frame knowing chat flickers over them.
- Line 11 (below the resources) shows only in the 32-bit client; do not rely on it.
- Line 12, the error line above the console, is outside the chat ring. The game opens it only when an error happens, writes its text there, and fades it after a while; it is centred. It is the stable place for one line of per-player status, buttons or a short notice.

Message lines, per player:
- `printAt(line, fmt, ...)`, `StringBuffer.printAt/DisplayAt` write only on the machine whose user equals the current player (`IsUserCP`). Make CP each machine's own player for the whole UI pass: at the start of the drawing code `const cp = getcurpl(); setcurpl(getuserplayerid());` and `setcurpl(cp);` at its end, or set CP to the player you mean before each call. Forgetting this shows the text to one player only.
- `printAt(line, "plain text")` with one literal string and no format arguments compiles to `DisplayTextAt` without that check: it shows on whichever machine CP points at, so it follows the same CP rule.
- Building the text locally is fine (it is screen memory). Deciding WHAT happens in the game from local input is not.

Error line:
- `eprintf`/`eprintln` raise the error on the current player's line by attempting a `CreateUnit` with an empty unit list (`raise_CCMU(CurrentPlayer)`) and then write the text on that player's machine. `eprintAll` does the same for every player. The attempt is a shared action: call these only on the shared path, under conditions every machine evaluates the same (shared state, never `getuserplayerid()`, `IsUserCP()`, local key/mouse/selection). On the shared path, `setcurpl(p); eprintf(...); setcurpl(cp);` shows the text to `p` only and is safe.
- When the text itself depends on local state (what this machine has selected, its mouse, its own menu), split it: a shared module calls `raise_CCMU(p)` for every player whose line should be open this frame, decided from shared state only; a local view, run AFTER it in the same frame, overwrites `0x640B60 + 218 * 12` on its own machine with `sprintf`. One more open after the line should disappear lets the view blank it with `" "`.
- Opening it every frame hides real game errors ("Cannot create more units", resource errors); keep it open only while something is shown.
- The line is centred. `\x12` right-aligns the whole line and `\x13` centres it; a line has one alignment. For click targets on it, measure the text's screen position instead of guessing.

Module (adapt names; one shared part and one local part, called in this order from `afterTriggerExec`):
```
// errline.eps — shared: decides whose error line is open; runs on every machine.
const LINE = 0x640B60 + 218 * 12;
const lineOn = PVariable();   // 1 = the line of that player was opened this frame
const shown = PVariable();    // 1 = it showed something last frame

function open() {
    foreach (p : EUDLoopPlayer("Human")) {
        const want = wantsLine(p);   // from SHARED state only (phase, hero alive, ...)
        if (want == 1 || shown[p] == 1) {
            raise_CCMU(p);
            lineOn[p] = 1;
        } else {
            lineOn[p] = 0;
        }
        shown[p] = want;
    }
}

// local part: writes only this machine's screen memory, no actions.
function draw() {
    const me = getuserplayerid();
    if (me >= 8 || lineOn[me] == 0) { return; }
    if (shown[me] == 1) {
        sprintf(LINE, "\x04{:s}", textFor(me));   // keep it within 218 bytes
    } else {
        sprintf(LINE, " ");                         // the frame after: blank it
    }
}
```
- `wantsLine` reads shared state; `textFor` may read local state. Nothing after `getuserplayerid()` in `draw` may call `eprintf`, `raise_CCMU`, `CreateUnit` or change shared variables.
- Bound every string: 218 bytes per line including colour codes and the terminator, counted in bytes (Korean is multi-byte). Truncate or shorten long text instead of letting it run into the next line.
