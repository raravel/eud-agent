// Run a converted generator inside the SC4J async test body.
const log = {info: (...args) => console.log(...args)};
const pending = [];
const enqueue = action => { pending.push(action); };
const toKey = key => {
    if (/^[A-Z]$/.test(key)) return 'Key' + key;
    if (/^\d$/.test(key)) return 'Digit' + key;
    if (/^F([1-9]|1[012])$/.test(key)) return key;
    if (/^KP_\d$/.test(key)) return 'Numpad' + key.slice(3);
    const code = {SPACE:'Space', ESCAPE:'Escape', ESC:'Escape', ENTER:'Enter', TAB:'Tab',
        SHIFT:'ShiftLeft', CTRL:'ControlLeft', ALT:'AltLeft', UP:'ArrowUp', DOWN:'ArrowDown',
        LEFT:'ArrowLeft', RIGHT:'ArrowRight', HOME:'Home', END:'End', INSERT:'Insert',
        DELETE:'Delete', BACKSPACE:'Backspace', PAGEUP:'PageUp', PAGEDOWN:'PageDown'}[key];
    if (!code) throw Error('Unsupported key: ' + key);
    return code;
};
let offset = 1;
const duration = n => {
    const ticks = n - offset;
    offset = 0;
    return ticks;
};
const aim = (x,y) => { view.centerOn(x,y); return view.toWindow(x,y); };
const normalize = value => Array.isArray(value) ? value.join('\n') : value;
let pointer;
const driver = {
    frame: () => control.getTick(),
    memory: a => memory.read(a),
    units: () => game.units.count(),
    deaths: (p,u) => game.players.get(p-1).getDeaths(UnitType.get(u)),
    text: () => game.messages.getLines().map(s => s.replace(/[\x00-\x1f\x7f-\x9f]/g,'')),
    expect: v => expect(normalize(v)),
    require: v => expect.required(normalize(v)),
    wait: n => async () => {
        const ticks = duration(n);
        if (ticks > 0) await control.advance(ticks);
    },
    until: (predicate,n) => async () => {
        const ticks = duration(n);
        if (predicate()) return 0;
        if (ticks <= 0) expect.required(false).toBe(true);
        const r = await control.advance(ticks,predicate);
        if (r.stoppedBy !== 'until') expect.required(r.stoppedBy).toBe('until');
        return r.ticksRun;
    },
    key: (k,n=8) => () => control.press(toKey(k),{ticks:n}),
    keyDown: k => enqueue(() => control.pressKey(toKey(k))),
    keyUp: k => enqueue(() => control.releaseKey(toKey(k))),
    shot: name => enqueue(() => control.screenshot(name)),
    view: (x,y) => enqueue(() => { view.centerOn(x,y); }),
    click: (x,y,button='left',ticks=8) => () => {
        const p = aim(x,y);
        return control.click(p.x,p.y,{button,ticks});
    },
    clickScreen: (x,y,button='left',ticks=8) => async () => {
        const p = view.screenToWindow(x,y);
        await control.movePointer(p.x,p.y);
        await control.advance(1);
        return control.click(p.x,p.y,{button,ticks});
    },
    mouse: (x,y) => enqueue(() => {
        const p = view.screenToWindow(x,y);
        return control.movePointer(p.x,p.y);
    }),
    press: (x,y,button='left') => enqueue(() => {
        pointer = aim(x,y);
        return control.pressButton(pointer.x,pointer.y,{button});
    }),
    release: (button='left') => enqueue(() => control.releaseButton(pointer.x,pointer.y,{button})),
    chat: text => enqueue(async () => {
        await control.press('Enter');
        await control.typeText(text);
        await control.press('Enter');
    }),
};
if (typeof onFrame === 'function') control.on('tick', onFrame);
if (typeof onUnitCreated === 'function') game.on('unitCreated', onUnitCreated);
async function flushInputs() {
    for (const action of pending.splice(0)) await action();
}
for (const method of ['wait','until','click','clickScreen','key']) {
    const makeAction = driver[method];
    driver[method] = async (...args) => {
        await flushInputs();
        return makeAction(...args)();
    };
}
await test(driver);
await flushInputs();
