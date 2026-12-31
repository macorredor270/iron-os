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
// The JIT against the interpreter: the same code compiled and, with more
// variables than the JIT takes, interpreted.
var many = "var _0"; for (var i = 1; i < 260; i++) many += ",_" + i; many += ";";
function same(x, y) { return x === y ? x !== 0 || 1 / x === 1 / y : x !== x && y !== y; }
function both(name, body, v) {
  var x = new Function("v", body)(v), y = new Function("v", many + body)(v);
  if (x.length !== y.length) bad.push(name);
  for (var k = 0; k < y.length; k++) if (!same(x[k], y[k])) { bad.push(name + "@" + k + "=" + x[k] + "/" + y[k]); break; }
}
var nums = [0, -0, 1, -1, 2.5, -7, 3, 32, 2147483647, -2147483648, 4294967297, -1e10, 1e300, NaN, Infinity, -Infinity];
var odd = [true, false, null, undefined, "3", "", 5, -0, NaN, 2];
var exprs = "+ - * / % ** & | ^ << >> >>> < > <= >= == != === !== && ||".split(" ").map(function (o) { return "a " + o + " b"; })
  .concat(["-a", "+a", "~a", "!a", "a % 7", "a % 4294967296", "a * 2 + b", "a ? 1 : 2", "a < 3 ? b : a", "typeof a"]);
exprs.forEach(function (e) {
  var body = "var n = v.length, r = []; for (var i = 0; i < n; i++) for (var j = 0; j < n; j++) { var a = v[i], b = v[j]; r[i * n + j] = " + e + "; } return r;";
  both(e, body, nums);
  both(e, body, odd);
});
both("mixed", "var s = 0, t = new Int32Array(8), f = new Float64Array(8), a = [1, 2, 3], o = {x: 1}, q = 0; " +
  "function c(k) { q += k; return k * 2; } " +
  "for (var i = 0; i < 100; i++) { t[i & 7] += i * 100000000; f[i % 8] += i / 3; a.push(i % 5); o.x += a[i]; s += c(i) + o.x; " +
  "var [m, n] = [i, s]; for (var z of [m, 1]) s += z; var p = {m: m, n}; s += p.m; s = s % 1000003; i++; i--; } " +
  "return [s, t.join(), f.join(), a.length, o.x, q];", 0);
// What compiled code hands to the interpreter and back.
both("lists", "function rest(a, ...b) { return a + b.length + arguments.length; } function args() { arguments[0]++; return arguments[0] + arguments.length; } " +
  "function own(x) { x += 1; return arguments[0]; } var s = 0; for (var i = 0; i < 90; i++) s += rest(i, 1, 2) + args(i, 'b') + own(i) + rest(...[i, 2]); return [s];", 0);
both("guards", "function risky(k) { if (k % 7 == 3) throw new RangeError('r' + k); if (k % 11 == 5) null.x; return k; } var s = 0, t = ''; " +
  "for (var i = 0; i < 90; i++) { try { s += risky(i); } catch (e) { t += e.name[0]; } finally { s += 1; } if (i % 50 == 49) try { continue; } finally { t += '.'; } } " +
  "function leave() { for (var k = 0; k < 50; k++) try { if (k == 40) return k; } finally { s += k; } } return [s, t, leave(), s];", 0);
both("pauses", "function* g(n) { try { for (var j = 0; j < n; j++) { var got = yield j * 1.5; if (got) j += got; } } finally { s += 100; } } var s = 0; " +
  "for (var i = 0; i < 40; i++) { for (var x of g(5)) { s += x; if (x > 4) break; } var it = g(9); it.next(); s += it.next(3).value; it.return(); } return [s];", 0);
both("closures", "var fs = [], s = 0; for (let i = 0; i < 60; i++) { let k = i * 2; fs.push(() => k++ + i); } for (var n = 0; n < 3; n++) for (var f of fs) s += f(); " +
  "function mk() { var c = 0; return { up() { return ++c; }, get now() { return c; } }; } var o = mk(); for (var i = 0; i < 80; i++) o.up(); return [s, o.now];", 0);
both("calls", "function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); } function P(x) { this.x = x; } P.prototype.get = function () { return this.x; }; " +
  "class Q extends P { get() { return super.get() + 1; } } var s = 0; for (var i = 0; i < 60; i++) s += new P(i).get() + new Q(i).get(); " +
  "function down(n) { return n ? 1 + down(n - 1) : 0; } return [fib(14), s, down(300)];", 0);
both("texts", "var t = '', u = ''; for (var i = 0; i < 70; i++) { t += i; u += u.length < 900 ? u + 'a' : 'b'; } return [t, u, t.length + u.length];", 0);
// Long enough to collect garbage many times while compiled code runs.
both("garbage", "var keep = [], s = 0; for (var i = 0; i < 15000; i++) { var o = { i: i, l: [i, { d: i }], t: 't' + i }; if (i % 150 == 0) keep.push(o); s += o.l[1].d; } " +
  "for (var o of keep) s += o.l[0] + o.t.length + o.i; return [s, keep.length];", 0);
var big = "var s = 0; for (var i = 0; i < 20; i++) { "; for (var i = 0; i < 700; i++) big += "s = (s * 3 + " + i + ") % 9973; ";
both("big", big + "} return [s];", 0);

var r = "ARCH-" + (bad.length ? "FAIL " + bad.join(" ") : "OK");
