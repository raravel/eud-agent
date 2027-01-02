async (api, execute) => {
    const visible = { ...api };
    let pairs = 0;
    const capture = async label => {
        try {
            await api.screenshot("__live_" + label);
        } catch (_) {
            console.warn("SC4J capture failed: " + label);
        }
    };
    for (const action of ["press", "click"]) {
        visible[action] = async (...args) => {
            if (++pairs > 3) return api[action](...args);
            await capture("before_" + action);
            const result = await api[action](...args);
            await capture("after_" + action);
            return result;
        };
    }
    if (api.getTick() > 0) {
        await capture("start");
    } else {
        let started = false;
        visible.advance = async (...args) => {
            const result = await api.advance(...args);
            if (!started) {
                started = true;
                await capture("start");
            }
            return result;
        };
    }
    try {
        return await execute(Object.freeze(visible));
    } catch (error) {
        await capture("error");
        throw error;
    }
}
