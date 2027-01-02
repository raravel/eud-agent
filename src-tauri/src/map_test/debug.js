// The part of a debug run in a client: samples of its state, recorded inputs and branches from a saved state.
// `debug.rs` evaluates it with the memory addresses to sample, the inputs to replay and whether to record.
((addresses, inputs, record) => {
    const SAMPLES = 256;
    const INPUTS = 8192;
    const INPUT_ACTIONS = ["movePointer", "pressButton", "releaseButton", "scroll", "pressKey", "releaseKey", "typeText", "quit"];
    // The inputs of an action that advances the game, before and after its ticks.
    const HELD_ACTIONS = {press: ["pressKey", "releaseKey"], click: ["pressButton", "releaseButton"]};
    const result = {timeline: [], branches: []};
    let stride = 1;
    let recorded = 0;
    let state;
    let hashes;

    const sample = () => ({
        frame: control.getTick(),
        hash: control.getSharedStateHash(),
        units: game.units.count(),
        memory: Object.fromEntries(addresses.map(address => ["0x" + address.toString(16), read(address)])),
    });
    const read = address => {
        try {
            return memory.read(address);
        } catch {
            return null;
        }
    };
    const getResult = () => ({...result, final: sample()});
    control.on("tick", tick => {
        hashes?.push([tick, control.getSharedStateHash()]);
        // A tick that runs again after a state was loaded has its sample.
        if (tick % stride !== 0 || tick <= (result.timeline.at(-1)?.frame ?? 0)) return;
        if (result.timeline.length >= SAMPLES) {
            stride *= 2;
            result.timeline = result.timeline.filter(row => row.frame % stride === 0);
            if (tick % stride !== 0) return;
        }
        result.timeline.push(sample());
    });

    // The map position of the upper left corner of the window, which a click depends on.
    const corner = () => view.toMap(0, 0);
    const showCorner = target => {
        const now = corner();
        if (now.x === target.x && now.y === target.y) return;
        // The middle of a map is never limited to its edge.
        const size = memory.read(0x57F1D4);
        const middle = {x: (size & 0xFFFF) * 16, y: (size >>> 16) * 16};
        view.centerOn(middle.x, middle.y);
        const shown = corner();
        view.centerOn(target.x + middle.x - shown.x, target.y + middle.y - shown.y);
    };

    const send = input => console.debug("map-debug-input " + JSON.stringify(input));
    const note = (action, args) => {
        if (++recorded > INPUTS) throw new Error("Too many recorded inputs");
        send({frame: control.getTick(), action, args, view: corner()});
    };
    // The client of a player who left or whose game ended is closed while the others go on.
    const sendResult = () => send({result: getResult()});
    const saved = new WeakMap();
    // `control` of a script calls this after each of its functions with the promise that it returned.
    const recordInput = (action, args, done) => {
        if (INPUT_ACTIONS.includes(action)) {
            note(action, args);
            if (action === "quit") sendResult();
        } else if (action in HELD_ACTIONS) {
            const [press, release] = HELD_ACTIONS[action];
            note(press, args);
            done.finally(() => note(release, args)).catch(() => {});
        } else if (action === "saveState") {
            done.then(state => saved.set(state, recorded), () => {});
        } else if (action === "loadState") {
            // The inputs and samples after the saved state belong to a course that no longer counts.
            done.then(() => {
                recorded = saved.get(args[0]);
                send({keep: recorded});
                result.timeline = result.timeline.filter(row => row.frame <= control.getTick());
            }, () => {});
        }
    };
    if (record) {
        globalThis.recordInput = recordInput;
        control.on("ended", end => {
            // A client that left has no game to read.
            if (end.reason !== "left") sendResult();
        });
    }

    // Advances to a tick and gives the inputs before it. Returns why it stopped early, or null.
    const play = async until => {
        for (const input of inputs.filter(input => input.frame >= control.getTick() && input.frame < until)) {
            const stop = await advance(input.frame - control.getTick());
            if (stop !== null) return stop;
            showCorner(input.view);
            await control[input.action](...input.args.map(value => value ?? undefined));
            if (input.action === "quit") return "cancelled";
        }
        return advance(until - control.getTick());
    };
    const advance = async ticks => {
        if (ticks <= 0) return null;
        const stop = (await control.advance(ticks)).stoppedBy;
        return stop === "ticks" ? null : stop;
    };

    // Keeps the state of the held game in place of the one kept before.
    const save = async () => {
        const earlier = state;
        try {
            state = await control.saveState();
        } catch (error) {
            result.snapshotUnavailable = String(error);
            return false;
        }
        if (earlier) await control.freeState(earlier);
        return true;
    };
    const load = () => control.loadState(state).then(() => true, () => false);

    // Plays to a tick and returns the hash after each tick too.
    const compare = async until => {
        hashes = [];
        const stop = await play(until);
        const played = {stop, hashes};
        hashes = undefined;
        return played;
    };

    // Releases the keys and buttons whose release was recorded after the tick.
    const releaseHeld = async tick => {
        const held = new Map();
        for (const {frame, action, args} of inputs) {
            const key = action.endsWith("Key") ? args[0] : args[2]?.button ?? "left";
            if (frame >= tick) continue;
            if (action.startsWith("press")) held.set(key, [action.replace("press", "release"), args]);
            if (action.startsWith("release")) held.delete(key);
        }
        for (const [action, args] of held.values()) await control[action](...args.map(value => value ?? undefined));
    };

    // Plays to the checkpoint, and from there without input and with each key. Returns why it stopped early, or null.
    const explore = async (checkpoint, frames, keys) => {
        const stop = await play(checkpoint);
        if (stop !== null) return stop;
        result.checkpoint = sample();
        if (checkpoint === frames && keys.length === 0) return null;
        await releaseHeld(checkpoint);
        if (!await save()) return advance(frames - checkpoint);
        const course = async key => {
            const ticks = frames - checkpoint;
            const stop = key === null ? await advance(ticks) : (await control.press(key, {ticks})).stoppedBy;
            return {...sample(), stop: stop === "ticks" ? null : stop};
        };
        result.baseline = await course(null);
        if (result.baseline.stop === "cancelled") return result.baseline.stop;
        for (const {code, key} of keys) {
            if (control.getState().state === "ended") break;
            await control.loadState(state);
            const branch = await course(key);
            result.branches.push({...branch, key: code, text: game.messages.getLines()});
            if (branch.stop === "cancelled") return branch.stop;
        }
        if (control.getState().state === "ended") {
            result.snapshotUnavailable = "The game ended, so it cannot go back to the checkpoint.";
            return result.baseline.stop;
        }
        await control.loadState(state);
        result.rewound = sample();
        return result.baseline.stop;
    };

    // The values that are compared after the states of two players differ.
    const details = () => {
        const units = [];
        for (let slot = 0; slot < 1700; slot++) {
            const start = 0x59CCA8 + slot * 336;
            if (read(start + 12)) units.push([slot, ...[8, 12, 40, 76, 100, 160].map(offset => read(start + offset))]);
        }
        return {
            state: sample(),
            minerals: Array.from({length: 8}, (_, player) => read(0x57F0F0 + player * 4)),
            deaths: Array.from(new Uint32Array(memory.readBytes(0x58A364, 12 * 228 * 4).buffer)),
            units,
        };
    };

    globalThis.debugRun = {
        play, save, load, compare, explore, details, getResult,
    };
    return 0;
})
