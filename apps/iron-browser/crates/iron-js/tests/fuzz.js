// Random functions, each run compiled and interpreted, which have to agree.
// `run(seed, count)` answers "" or the first function that does not.
var seed = 1;
function rnd(n) {
  seed = (Math.imul(seed, 1103515245) + 12345) & 0x7fffffff;
  return (seed >>> 8) % n;
}
function pick(list) { return list[rnd(list.length)]; }

var NUMBERS = ["0", "-0", "1", "-1", "2", "7", "0.5", "-3.75", "31", "32", "33", "255", "1e3", "4095", "4096",
  "2147483647", "-2147483648", "2147483648", "4294967295", "4294967296", "9007199254740991", "1e19", "-1e19",
  "9223372036854775807", "-9223372036854775808", "1e300", "5e-324", "NaN", "Infinity", "-Infinity"];
var OTHERS = ["true", "false", "null", "undefined", "'7'", "''", "'ab'", "'x\u00e9'", "[1, 2]", "{ x: 3 }", "12n"];
var VARS = ["a", "b", "c", "d", "e"];
var ARITH = ["+", "-", "*", "/", "%", "+", "-"];
var BITS = ["&", "|", "^", "<<", ">>", ">>>"];
var COMPARE = ["<", ">", "<=", ">=", "==", "!=", "===", "!=="];

function expr(depth) {
  if (depth <= 0) {
    switch (rnd(8)) {
      case 0: case 1: case 2: case 3: return pick(VARS);
      case 4: return "i";
      case 5: return pick(OTHERS);
      default: return "(" + pick(NUMBERS) + ")";
    }
  }
  var x = expr(depth - 1), y = expr(depth - 1 - rnd(2));
  switch (rnd(24)) {
    case 0: case 1: case 2: case 3: case 4: return "(" + x + " " + pick(ARITH) + " " + y + ")";
    case 5: case 6: case 7: return "(" + x + " " + pick(BITS) + " " + y + ")";
    case 8: case 9: return "(" + x + " " + pick(COMPARE) + " " + y + ")";
    case 10: return "(" + x + " % " + pick(["2", "7", "1000", "1024", "65536", "1000003", "2147483647"]) + ")";
    case 11: return "(" + x + " | 0)";
    case 12: return pick(["-", "+", "~", "!", "typeof ", "void "]) + "(" + x + ")";
    case 13: return "(" + x + " ? " + y + " : " + pick(VARS) + ")";
    case 14: return "(" + x + pick([" && ", " || ", " ?? "]) + y + ")";
    case 15: return "arr[" + x + " & 3]";
    case 16: return "arr[" + x + "]";
    case 17: return "ints[" + x + " & 7]";
    case 18: return "floats[" + x + " & 7]";
    case 19: return "obj." + pick(["x", "y", "z", "nothing"]);
    case 20: return "add(" + x + ", " + y + ")";
    case 21: return "(" + pick(VARS) + pick([" = ", " += ", " -= ", " *= ", " |= "]) + x + ")";
    case 22: return "`${typeof " + pick(VARS) + "}" + rnd(9) + "`";
    default: return pick(["Math.floor", "Math.abs", "String", "Number", "isNaN", "rest"]) + "(" + pick(["i", "a", "1.5"]) + ")";
  }
}

function block(depth) {
  var out = "";
  for (var n = 1 + rnd(3); n > 0; n--) out += statement(depth - 1);
  return "{ " + out + "} ";
}

function statement(depth) {
  var v = pick(VARS), x = expr(rnd(3)), k = "k" + rnd(1000000);
  if (depth <= 0) {
    switch (rnd(12)) {
      case 0: return "arr[" + rnd(5) + "] = " + x + "; ";
      case 1: return "ints[i & 7] = " + x + "; ";
      case 2: return "floats[i & 7] = " + x + "; ";
      case 3: return "obj." + pick(["x", "y", "z"]) + pick([" = ", " += "]) + x + "; ";
      case 4: return v + pick(["++", "--"]) + "; ";
      case 5: return "note(" + x + "); ";
      default: return v + pick([" = ", " = ", " += ", " -= ", " ^= "]) + x + "; ";
    }
  }
  switch (rnd(15)) {
    case 0: case 1: return "if (" + x + ") " + block(depth) + (rnd(2) ? "else " + block(depth) : "");
    case 2: return "for (var " + k + " = 0; " + k + " < " + (1 + rnd(6)) + "; " + k + "++) " + block(depth);
    case 3: return "for (let " + k + " = 0; " + k + " < 3; " + k + "++) { later.push(() => " + k + " + i); " + statement(0) + "} ";
    case 4: return "try " + block(depth) + "catch (error) { note(error.name); " + statement(0) + "} ";
    case 5: return "try " + block(depth) + "finally " + block(depth);
    case 6: return "try { if (" + x + ") throw " + expr(1) + "; } catch (error) { " + v + " = error; } ";
    case 7: return "for (var " + k + " of [i, " + x + ", 2]) " + block(depth);
    case 8: return "for (var " + k + " in obj) { note(" + k + "); if (" + x + ") break; } ";
    case 9: return "switch (" + x + ") { case 1: " + statement(0) + "case i: " + statement(0) + "break; default: " + statement(0) + "} ";
    case 10: return "var [" + pick(["a", "b"]) + ", " + pick(["c", "d"]) + " = 5] = [" + x + "]; ";
    case 11: return "var " + k + " = { x: " + x + ", ...obj }; note(" + k + ".x); ";
    case 12: return "a = rest(..." + pick(["arr", "[1, i]"]) + "); ";
    case 13: return "for (var " + k + " of count(3)) { note(" + k + "); " + statement(0) + "} ";
    default: return v + " = " + x + "; " + statement(0);
  }
}

// What the functions use. `later` runs at the end: what closures captured.
var HEAD = "var arr = [1, 2.5, 'three', null], obj = { x: 1, y: -0, z: 'z' }, later = [], log = []; " +
  "var ints = new Int32Array(8), floats = new Float64Array(8); " +
  "function note(v) { if (log.length < 200) log.push(show(v)); } " +
  "function add(p, q) { return p + q; } " +
  "function rest(first, ...more) { return more.length + arguments.length; } " +
  "function* count(n) { for (var j = 0; j < n; j++) yield j * n; } ";
var TAIL = "note(later.map(f => f()).join()); [a, b, c, d, e, ...arr, ...ints, ...floats, obj.x, obj.y, obj.z].forEach(note); return log.join(); ";
// More variables than compiled code has: these are interpreted.
var MANY = "var _0"; for (var i = 1; i < 260; i++) MANY += ", _" + i; MANY += "; ";

function show(v) {
  if (typeof v === "number") return Object.is(v, -0) ? "-0" : String(v);
  if (typeof v === "object" && v !== null) return Array.isArray(v) ? "[" + v.length + "]" : "{}";
  return typeof v + ":" + String(v).slice(0, 60) + (typeof v === "string" ? v.length : "");
}
function answer(body) {
  try {
    var f = new Function("show", "a", "b", "c", "d", "e", body);
    // Twice: the second time with what the first one taught.
    return f(show, 1, 2.5, -7, 0, 3) + "/" + f(show, "s", 4294967296, null, -0, 1e10);
  } catch (error) { return error.name + ": " + error.message; }
}
function run(from, count) {
  for (var n = from; n < from + count; n++) {
    seed = n * 7919 + 1;
    var body = "";
    for (var k = 2 + rnd(4); k > 0; k--) body += statement(1 + rnd(3));
    body = HEAD + "for (var i = 0; i < 24; i++) { " + body +
      "if (typeof a === 'string' && a.length > 99) a = 1; if (typeof b === 'string' && b.length > 99) b = 2; " +
      "if (typeof c === 'string' && c.length > 99) c = 3; if (typeof d === 'string' && d.length > 99) d = 4; " +
      "if (typeof e === 'string' && e.length > 99) e = 5; if (typeof obj.x === 'string' && obj.x.length > 99) obj.x = 6; " +
      "if (typeof obj.z === 'string' && obj.z.length > 99) obj.z = 7; if (later.length > 40) later = []; } " + TAIL;
    var compiled = answer(body), interpreted = answer(MANY + body);
    if (compiled !== interpreted) return "seed " + n + ": " + compiled + " <> " + interpreted + " in " + body.slice(HEAD.length);
  }
  return "";
}
