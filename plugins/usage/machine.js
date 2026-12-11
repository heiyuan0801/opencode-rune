// Request identity belongs to the loading state, so a closed or reopened dialog drops late replies.
const machine = {};

machine.step = function (state, event) {
    if (event.type === "load") {
        const effect = { type: "read", directory: event.directory, server: event.server };
        return [{ status: "loading", effect }, effect];
    }
    if (event.type === "close") return [{ status: "closed" }];
    if (state.status !== "loading" || state.effect !== event.effect) return [state];
    if (event.type === "loaded") return [{ status: "ready", info: event.info }];
    if (event.type === "failed") return [{ status: "failed", message: event.message }];
    return [state];
};

module.exports = machine;
