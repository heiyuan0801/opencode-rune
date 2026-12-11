const periods = ["daily", "weekly", "monthly", "total"];

function nullableNumber(value) {
    return value === null || Number.isFinite(value);
}

function nullableText(value) {
    return value === null || typeof value === "string";
}

const limits = {};

limits.parseInfo = function (info) {
    if (!info || !["ready", "needs_auth", "unavailable", "key_unavailable"].includes(info.status)
        || ![null, "account", "key"].includes(info.method)
        || !nullableText(info.email) || !nullableText(info.message)
        || !nullableNumber(info.balance) || !nullableNumber(info.remaining) || !nullableNumber(info.totalUsed)
        || typeof info.unit !== "string" || !Array.isArray(info.subscriptions)) return null;
    for (const plan of info.subscriptions) {
        if (!plan || typeof plan.name !== "string" || !nullableNumber(plan.expiresAt) || !Array.isArray(plan.windows)) return null;
        for (const window of plan.windows) {
            if (!window || !periods.includes(window.period) || !Number.isFinite(window.limit) || window.limit <= 0
                || !nullableNumber(window.used) || !nullableNumber(window.resetsAt)) return null;
        }
    }
    return info;
};

// The existing Rust usage story supplies the former budget payload as fixture data.
limits.previewInfo = function (data) {
    if (!data || !data.workspace || !Array.isArray(data.budgets)) return null;
    return {
        status: "ready", method: "account", email: null, balance: null, remaining: null, totalUsed: null, unit: "USD", message: null,
        subscriptions: data.budgets.filter((budget) => budget && budget.limit > 0).map((budget) => ({
            name: (budget.vendors || []).join("、") || "共享额度",
            expiresAt: null,
            windows: [{ period: "total", used: budget.spent, limit: budget.limit, resetsAt: budget.resetsAt }],
        })),
    };
};

limits.amount = function (I18n, value, unit) {
    const money = unit.toUpperCase() === "USD";
    const formatted = money
        ? I18n.Number(value > 0 && value < 0.01 ? 0.01 : value, {
            style: "currency", currency: "USD", maxFraction: 2, localePattern: true,
        })
        : I18n.Number(value, { maxFraction: 2 }) + " " + unit;
    return money && value > 0 && value < 0.01 ? "<" + formatted : formatted;
};

module.exports = limits;
