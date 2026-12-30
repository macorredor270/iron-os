var bad = [];
function t(n, got, want) { if (String(got) !== String(want)) bad.push(n + "=" + got); }
var s = ""; for (var i = 0; i < 100; i++) s += "x" + (i % 10);
t("global", s.length + s.slice(-4), "200x8x9");
var o = { s: "" }; for (var i = 0; i < 100; i++) o.s += "ab";
t("prop", o.s.length, 200);
var kept = s; s += "!"; t("shared", kept.length + "," + s.length, "200,201");
var p = { s: "a" }, q = p.s; p.s += "b"; t("propshared", q + p.s, "aab");
var z = Object.freeze({ s: "a" }); z.s += "b"; t("frozen", z.s, "a");
var w = [], g = { get s() { return "a"; }, set s(v) { w.push(v); } };
g.s += "b"; t("setter", w + g.s, "aba");
var pr = { s: "p" }, c = Object.create(pr); c.s += "q"; t("inherit", pr.s + c.s, "ppq");
t("completion", eval("var u = `k`; u; u += `l`") + u, "klkl");
var log = [], h = { n: 1 };
function obj() { log.push("obj"); return h; }
function val() { log.push("val"); return 2; }
t("order", (obj().n += val()) + "," + h.n + "," + log, "3,3,obj,val");
var e = "no"; try { var nil = null; nil.n += val(); } catch (x) { e = x.name; }
t("nullbase", e + log.length, "TypeError2");
function hot() { var o = { n: 0 }; for (var i = 0; i < 100; i++) o.n += i; return o.n; }
t("hot", hot() + "," + hot(), "4950,4950");
function ro() { "use strict"; var f = Object.freeze({ n: 1 }); f.n += 1; }
try { ro(); e = "no"; } catch (x) { e = x.name; }
t("strict", e, "TypeError");
var A = Array.prototype, l = { length: 2 ** 53 - 1 };
l[2 ** 53 - 2] = "z";
t("splice", A.splice.call(l, -1, 1, "y") + l[2 ** 53 - 2], "zy");
t("push", A.push.call({ length: 2 ** 53 - 3 }, 1), 2 ** 53 - 2);
t("search", A.indexOf.call(l, "y", -5), 2 ** 53 - 2);
A.copyWithin.call(l, -2, -1); t("copy", l[2 ** 53 - 3] + A.at.call(l, -1), "yy");
t("plain", [1, 2, 3].includes(3, -1) + "," + [1, 2, 3].fill(0, -1), "true,1,2,0");
var r = "ARCH-" + (bad.length ? "FAIL " + bad.join(" ") : "OK");
