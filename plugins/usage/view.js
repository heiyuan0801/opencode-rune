const ui = require("@opencode/ui");
const limits = require("./limits");

const LABELS = { daily: "日额度", weekly: "周额度", monthly: "月额度", total: "总额度" };

function label(text, color, size) {
    return ui.text(text, { size: size || 13, lineHeight: (size || 13) + 6, color, wrap: true, w: "full" });
}

function panel(children) {
    return ui.col({ w: "full", pad: 12, gap: 6, radius: 8, fill: "bg-base", border: "border-base", borderWidth: 0.5 }, children);
}

function time(I18n, at) {
    return I18n.Date(at, "monthDay") + " " + I18n.Date(at, "time");
}

function planNode(I18n, plan, unit) {
    const children = [label(plan.name, "text-chrome")];
    if (plan.expiresAt != null) children.push(label("到期 " + time(I18n, plan.expiresAt), "text-muted"));
    for (const window of plan.windows) {
        const cap = limits.amount(I18n, window.limit, unit);
        const usage = window.used == null ? "上限 " + cap : limits.amount(I18n, window.used, unit) + " / " + cap;
        children.push(label(LABELS[window.period] + " · " + usage, "text-chrome"));
        if (window.used != null) {
            const fill = Math.min(1, Math.max(0, window.used / window.limit));
            children.push(ui.row({ w: "full", h: 6, radius: 3, fill: "surface-3", clip: true }, [
                ui.box({ h: 6, grow: fill, fill: fill === 1 ? "status-danger-strong" : "surface-inverse" }),
                ui.spacer({ grow: 1 - fill }),
            ]));
        }
        if (window.resetsAt != null) children.push(label("重置 " + time(I18n, window.resetsAt), "text-muted", 12));
    }
    return panel(children);
}

function accountNode(I18n, info) {
    const children = [label(info.method === "key" ? "API Key 登录" : info.email || "WeiLai.Chat 账号登录", "text-muted")];
    if (info.balance != null) children.push(label("账户余额  " + limits.amount(I18n, info.balance, info.unit), "text-chrome", 20));
    if (info.remaining != null && info.remaining !== info.balance) {
        children.push(label("剩余额度  " + limits.amount(I18n, info.remaining, info.unit), "text-chrome", 18));
    }
    if (info.totalUsed != null) children.push(label("累计用量  " + limits.amount(I18n, info.totalUsed, info.unit), "text-muted"));
    if (info.message) children.push(label(info.message, "text-muted"));
    return panel(children);
}

function failure(message, retry) {
    return panel([
        label(message || "暂时无法读取 WeiLai.Chat 余额。", "text-muted"),
        ui.row({}, [ui.button({ text: "重试", variant: "neutral", size: "normal", onPress: retry })]),
    ]);
}

const view = {};

view.render = function (I18n, load, callbacks) {
    const children = [];
    const info = load.info;
    if (load.status === "loading") {
        children.push(ui.row({ w: "full", minH: 72, center: true }, [ui.loader({})]));
    } else if (load.status === "failed" || info.status === "unavailable") {
        children.push(failure(load.message || info && info.message, callbacks.onRetry));
    } else if (info.status === "needs_auth") {
        children.push(panel([label(info.message || "请先在供应商设置中连接 WeiLai.Chat。", "text-muted")]));
    } else {
        children.push(accountNode(I18n, info));
        for (const plan of info.subscriptions) children.push(planNode(I18n, plan, info.unit));
    }
    return ui.col({ w: "full" }, [
        ui.dialogHeader({ title: "WeiLai.Chat 余额", closeLabel: I18n.T("ui.common.close"), wrapTitle: false }),
        ui.col({ w: "full", gap: 10, px: 16, pb: 16 }, [
            ...children,
            ui.row({ w: "full", justify: "end" }, [
                ui.button({ text: "查看明细 / 充值", variant: "neutral", size: "normal", onPress: callbacks.onDetails }),
            ]),
        ]),
    ]);
};

module.exports = view;
