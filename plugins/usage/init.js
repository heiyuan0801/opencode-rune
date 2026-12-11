// Retain the Usage command's position from packages/app/src/composer/commands.tsx.
const plugin = require("@opencode/plugin");
const limits = require("./limits");
const machine = require("./machine");

module.exports = plugin.defineWindow((ctx) => {
    const I18n = ctx.GetService("I18n");
    const Composer = ctx.GetService("Composer");
    const Server = ctx.GetService("Server");
    const Servers = ctx.GetService("Servers");
    const Sessions = ctx.GetService("Sessions");
    const Dialog = ctx.GetService("Dialog");
    const System = ctx.GetService("System");
    const Theme = ctx.GetService("Theme");
    const changed = ctx.CreateSignal();

    let open = { status: "closed" };

    function pending(effect) {
        return open.status === "loading" && open.effect === effect
            && Servers.Current() === effect.server && Composer.Directory() === effect.directory;
    }

    function unavailable(result) {
        return result.status === 400 && /RPC is unavailable/i.test(result.text || JSON.stringify(result.json || {}));
    }

    function finish(effect, event) {
        if (!pending(effect)) return;
        const [next] = machine.step(open, { ...event, effect });
        open = { ...next, server: effect.server, directory: effect.directory };
        changed.Fire();
    }

    function read(effect) {
        if (!Server.IsLive()) {
            finish(effect, { type: "failed", message: "请连接 OpenCode 服务后查看 WeiLai.Chat 余额。" });
            return;
        }
        task.spawn(async () => {
            try {
                const query = () => Server.RpcAsync("rune.weilai-chat", "getBalance", {}, {
                    ...(effect.server != null ? { server: effect.server } : {}),
                    directory: effect.directory,
                    timeout: 20,
                });
                let result = await query();
                for (const delay of [0.3, 0.6, 0.9, 1.2]) {
                    if (!unavailable(result) || !pending(effect)) break;
                    await task.wait(delay);
                    if (!pending(effect)) return;
                    result = await query();
                }
                const info = result.ok ? limits.parseInfo(result.json && result.json.output) : null;
                if (info) {
                    finish(effect, { type: "loaded", info });
                } else {
                    finish(effect, {
                        type: "failed",
                        message: unavailable(result)
                            ? "WeiLai.Chat 余额插件暂不可用，请重试。"
                            : result.status === 400
                                ? "WeiLai.Chat 服务拒绝了余额查询请求。"
                                : "暂时无法连接 WeiLai.Chat，请重试。",
                    });
                }
            } catch {
                finish(effect, { type: "failed", message: "暂时无法连接 WeiLai.Chat，请重试。" });
            }
        });
    }

    function begin() {
        const [next, effect] = machine.step(open, {
            type: "load",
            directory: Composer.Directory(),
            server: Servers.Current(),
        });
        open = { ...next, server: effect.server, directory: effect.directory };
        changed.Fire();
        read(effect);
    }

    function dismiss() {
        [open] = machine.step(open, { type: "close" });
    }

    function previewState(data) {
        if (!data || typeof data.load !== "string") return null;
        switch (data.load) {
            case "ready": {
                const info = limits.parseInfo(data.info) || limits.previewInfo(data.info);
                return info ? { status: "ready", info } : { status: "failed" };
            }
            case "signed-out":
                return { status: "ready", info: { status: "needs_auth" } };
            case "loading":
                return { status: "loading" };
            default:
                return { status: "failed" };
        }
    }

    ctx.AddCommand({
        id: "view",
        title: "WeiLai.Chat 余额",
        description: "查看账户余额与订阅额度",
        order: 560,
        slash: { name: "usage" },
        enabled: () => Composer.Active() || Server.IsLive(),
        run: () => {
            Dialog.Open("main");
            begin();
        },
    });
    ctx.AddDialog({
        id: "main",
        title: "WeiLai.Chat 余额",
        size: "normal",
        layer: "standard",
        radius: 12,
        render: (v, props) => {
            if (open.status === "closed" && !props.data) return null;
            const current = open.server === Servers.Current() && open.directory === Composer.Directory();
            const load = previewState(props.data) || (current ? open : { status: "loading" });
            if (load.status === "closed") return null;
            const previewKey = props.data && props.data.key != null ? String(props.data.key) : "";
            const memo = `${changed.Version()}:${load.status}:${previewKey}:${Theme.Current().id}:${Theme.IsDark()}:${I18n.Locale().id}`;
            return v.Memo("usage-dialog-body", memo, () => require("./view.js").render(I18n, load, {
                onRetry: begin,
                onDetails: () => System.OpenExternal("https://weilai.chat/dashboard"),
            }));
        },
        onDismiss: dismiss,
    });

    function refreshOpen() {
        if (open.status !== "closed" && Dialog.IsOpen("main")) begin();
    }
    function refreshTarget() {
        if (open.status === "closed") return;
        if (open.server !== Servers.Current() || open.directory !== Composer.Directory()) refreshOpen();
    }
    Server.Connected.Connect((connected) => {
        if (connected) refreshOpen();
    });
    Servers.Changed.Connect(refreshTarget);
    Sessions.RoutedChanged.Connect(refreshTarget);
    function refreshAccount(event) {
        const payload = event.data;
        const data = payload && payload.integrationID == null ? payload.data : payload;
        if (data && data.integrationID === "weilai-chat") refreshOpen();
    }
    Server.OnEvent("credential.switched").Connect(refreshAccount);
    Server.OnEvent("credential.updated").Connect(refreshAccount);
    ctx.Disposing.Connect(dismiss);
});
