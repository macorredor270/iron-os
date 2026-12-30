// The DOM of IRON Browser: the classes pages see, over the natives of
// `dom.rs` (`$iron_dom`) and the events of `web.js` (`$iron_web`).
(function (w) {
  'use strict';
  var dom = w.$iron_dom, web = w.$iron_web;
  delete w.$iron_dom;
  
  var domError = web.domError, dispatch = web.dispatch, report = web.report, has = web.has;
  var publish = web.publish, absolute = web.pageUrl;
  var getAttr = dom.getAttribute, hasAttr = dom.hasAttribute;
  var document;

  function illegal() { throw new TypeError('Illegal constructor'); }
  function make(Class) { return Object.create(Class.prototype); }
  // Gives prototypes members the way WebIDL does: enumerable accessors.
  function mix(Class, members) {
    Object.defineProperties(Class.prototype, Object.getOwnPropertyDescriptors(members));
  }
  function getter(Class, name, get, set) {
    Object.defineProperty(Class.prototype, name, { get: get, set: set, enumerable: true, configurable: true });
  }
  function natives(Class, names) {
    names.split(' ').forEach(function (name) { getter(Class, name, dom[name]); });
  }
  function hidden(object, name, value) {
    Object.defineProperty(object, name, { value: value, writable: true, configurable: true });
  }
  function kebab(name) { return name.replace(/[A-Z]/g, function (c) { return '-' + c.toLowerCase(); }); }
  function camel(name) { return name.replace(/-([a-z])/g, function (_, c) { return c.toUpperCase(); }); }
  function later(f) { w.setTimeout(f, 0); }
  function lower(value) { return String(value).toLowerCase(); }
  function words(text) { return String(text).split(/[ \t\n\f\r]+/).filter(Boolean); }

  // ---- lists of nodes ----
  var list = Array.prototype;
  class NodeList {
    constructor() { illegal(); }
    item(index) { return this[index >>> 0] || null; }
  }
  class HTMLCollection {
    constructor() { illegal(); }
    item(index) { return this[index >>> 0] || null; }
    namedItem(name) {
      name = String(name);
      for (var i = 0; name && i < this.length; i += 1) {
        if (getAttr.call(this[i], 'id') === name || getAttr.call(this[i], 'name') === name) return this[i];
      }
      return null;
    }
  }
  class NamedNodeMap {
    constructor() { illegal(); }
    item(index) { return this[index >>> 0] || null; }
    getNamedItem(name) { return this.$owner.getAttributeNode(name); }
    setNamedItem(node) { return this.$owner.setAttributeNode(node); }
    removeNamedItem(name) {
      var node = this.getNamedItem(name);
      if (!node) throw domError('NotFoundError');
      return this.$owner.removeAttributeNode(node);
    }
  }
  NamedNodeMap.prototype.getNamedItemNS = function (_, name) { return this.getNamedItem(name); };
  ['forEach', 'keys', 'values', 'entries'].forEach(function (name) { hidden(NodeList.prototype, name, list[name]); });
  [NodeList, HTMLCollection, NamedNodeMap].forEach(function (Class) {
    hidden(Class.prototype, Symbol.iterator, list[Symbol.iterator]);
  });
  // A list that never changes.
  function fixed(nodes, Class) {
    var out = Object.assign(make(Class || NodeList), nodes);
    hidden(out, 'length', nodes.length);
    return out;
  }
  // A list that follows the document: `read` runs again after every change.
  function isIndex(key) {
    var c = typeof key === 'string' ? key.charCodeAt(0) : 0;
    return c > 47 && c < 58 && String(key >>> 0) === key;
  }
  var follow = {
    get: function (cell, key) {
      if (key === 'length') return current(cell).length;
      if (isIndex(key)) return current(cell)[key];
      if (typeof key === 'string' && !(key in cell) && cell instanceof HTMLCollection) {
        return find(cell, key) || undefined;
      }
      // `element.attributes.name`, which jQuery 1.x reads at start-up.
      if (typeof key === 'string' && !(key in cell) && cell instanceof NamedNodeMap) {
        return cell.$owner.getAttributeNode(key) || undefined;
      }
      return cell[key];
    },
    has: function (cell, key) {
      if (isIndex(key)) return key < current(cell).length;
      return key === 'length' || key in cell ||
        (typeof key === 'string' && cell instanceof HTMLCollection && !!find(cell, key));
    },
    ownKeys: function (cell) { return Object.keys(current(cell)); },
    getOwnPropertyDescriptor: function (cell, key) {
      if (!isIndex(key) || !(key < current(cell).length)) return undefined;
      return { value: current(cell)[key], enumerable: true, configurable: true, writable: false };
    },
    set: function (cell, key, value) { if (!isIndex(key)) cell[key] = value; return true; }
  };
  function current(cell) {
    var version = dom.version();
    if (cell.$at !== version) { cell.$list = cell.$read(); cell.$at = version; }
    return cell.$list;
  }
  function find(cell, name) { return HTMLCollection.prototype.namedItem.call(current(cell), name); }
  function live(Class, read, owner) {
    var cell = make(Class);
    cell.$read = read;
    cell.$at = -1;
    cell.$owner = owner;
    return new Proxy(cell, follow);
  }

  // ---- Node ----
  class Node extends EventTarget {
    constructor() { super(); illegal(); }
    get childNodes() {
      var self = this;
      return this.$childNodes || (this.$childNodes = live(NodeList, function () { return dom.childNodes.call(self); }));
    }
    get nodeName() {
      switch (this.nodeType) {
        case 3: return '#text';
        case 8: return '#comment';
        case 9: return '#document';
        case 11: return '#document-fragment';
        default: return this.tagName;
      }
    }
    get nodeValue() { return dom.getData.call(this); }
    set nodeValue(value) { if (dom.getData.call(this) !== null) dom.setText.call(this, value === null ? '' : String(value)); }
    get textContent() { return this.nodeType === 9 ? null : dom.getText.call(this); }
    set textContent(value) {
      if (this.nodeType === 9) return;
      clear(this);
      dom.setText.call(this, value === null || value === undefined ? '' : String(value));
    }
    get ownerDocument() {
      if (this === document) return null;
      if (!others) return document;
      var root = dom.root.call(this);
      return root === this || root.nodeType !== 9 ? document : root;
    }
    get baseURI() { return document.baseURI; }
    get isConnected() {
      var root = dom.root.call(this);
      while (root instanceof ShadowRoot) root = dom.root.call(root.host);
      return root.nodeType === 9;
    }
    getRootNode(options) {
      var root = dom.root.call(this);
      while (options && options.composed && root instanceof ShadowRoot) root = dom.root.call(root.host);
      return root;
    }
    hasChildNodes() { return dom.firstChild.call(this) !== null; }
    appendChild(child) { return place(this, child, null); }
    insertBefore(child, before) {
      if (arguments.length < 2) throw new TypeError('2 arguments required');
      return place(this, child, before);
    }
    removeChild(child) {
      if (!(child instanceof Node)) throw new TypeError('parameter 1 is not a Node');
      if (dom.parentNode.call(child) !== this) throw domError('NotFoundError', 'the node is not a child of this one');
      take(child);
      return child;
    }
    replaceChild(child, old) {
      if (!(old instanceof Node)) throw new TypeError('parameter 2 is not a Node');
      if (dom.parentNode.call(old) !== this) throw domError('NotFoundError', 'the node is not a child of this one');
      if (child === old) return old;
      place(this, child, old);
      take(old);
      return old;
    }
    cloneNode(deep) { return dom.clone.call(this, !!deep); }
    contains(other) { return !!other && dom.contains.call(this, other); }
    isSameNode(other) { return this === other; }
    isEqualNode(other) {
      if (!other || this.nodeType !== other.nodeType) return false;
      if (this.nodeType === 1 || this.nodeType === 11) return dom.getHtml.call(this, true) === dom.getHtml.call(other, true);
      return dom.getText.call(this) === dom.getText.call(other);
    }
    compareDocumentPosition(other) {
      if (this === other) return 0;
      if (dom.root.call(this) !== dom.root.call(other)) return 1 | 32 | 4;
      if (dom.contains.call(this, other)) return 16 | 4;
      if (dom.contains.call(other, this)) return 8 | 2;
      return dom.before.call(this, other) ? 4 : 2;
    }
    normalize() {
      var node = this.firstChild;
      while (node) {
        var next = node.nextSibling;
        if (node.nodeType === 3) {
          while (next && next.nodeType === 3) {
            node.data += next.data;
            take(next);
            next = node.nextSibling;
          }
          if (!node.data) take(node);
        } else node.normalize();
        node = next;
      }
    }
    lookupNamespaceURI() { return HTML_NS; }
    lookupPrefix() { return null; }
    isDefaultNamespace(ns) { return ns === HTML_NS; }
    $up(event) {
      if (this === document) return event.type === 'load' ? null : w;
      return dom.parentNode.call(this);
    }
  }
  natives(Node, 'nodeType parentNode parentElement firstChild lastChild nextSibling previousSibling');
  Object.entries({ ELEMENT_NODE: 1, ATTRIBUTE_NODE: 2, TEXT_NODE: 3, CDATA_SECTION_NODE: 4,
    PROCESSING_INSTRUCTION_NODE: 7, COMMENT_NODE: 8, DOCUMENT_NODE: 9, DOCUMENT_TYPE_NODE: 10,
    DOCUMENT_FRAGMENT_NODE: 11, DOCUMENT_POSITION_DISCONNECTED: 1, DOCUMENT_POSITION_PRECEDING: 2,
    DOCUMENT_POSITION_FOLLOWING: 4, DOCUMENT_POSITION_CONTAINS: 8, DOCUMENT_POSITION_CONTAINED_BY: 16,
    DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC: 32 }).forEach(function (pair) {
    Node[pair[0]] = Node.prototype[pair[0]] = pair[1];
  });
  var HTML_NS = 'http://www.w3.org/1999/xhtml', SVG_NS = 'http://www.w3.org/2000/svg',
    MATH_NS = 'http://www.w3.org/1998/Math/MathML';
  // Whether there is any document besides the page's.
  var others = false;

  // Every insertion goes through here, and every removal through `take`.
  function place(parent, child, before) {
    if (!(child instanceof Node)) throw new TypeError('parameter 1 is not a Node');
    if (before && !(before instanceof Node)) throw new TypeError('parameter 2 is not a Node');
    var nodes = child.nodeType === 11 ? dom.childNodes.call(child) : null;
    var moved = customs > 0 && !nodes && child.isConnected;
    var result = dom.insert.call(parent, child, before || null);
    if (typeof result === 'string') {
      if (result === 'TypeError') throw new TypeError('the node cannot be inserted');
      throw domError(result, 'the node cannot be inserted here');
    }
    if (result) {
      if (moved) gone(child);
      if (parent.isConnected) (nodes || [child]).forEach(arrived);
    }
    return child;
  }
  function take(node) {
    var was = customs > 0 && node.isConnected;
    if (dom.remove.call(node) && was) gone(node);
  }
  function clear(node) {
    if (customs > 0 && node.isConnected) dom.childNodes.call(node).forEach(take);
  }
  // The elements of a subtree, shadow trees included. `hooked` leaves out
  // those that neither load something, are custom nor hold a shadow tree.
  function eachElement(node, visit, hooked) {
    if (node.nodeType === 1) visit(node);
    (hooked ? dom.hooked.call(node) : dom.byTag.call(node, '*')).forEach(function (element) {
      visit(element);
      if (shadowOf(element)) eachElement(element.$shadow, visit, hooked);
    });
    if (shadowOf(node)) eachElement(node.$shadow, visit, hooked);
  }
  // The shadow root of an element; `<template shadowrootmode>` makes one too.
  function shadowOf(element) {
    if (element.$shadow || element.nodeType !== 1) return element.$shadow;
    var root = dom.shadow.call(element, false);
    if (!root) return undefined;
    element.$shadow = root;
    root.$declared = true;
    hidden(root, 'mode', getAttr.call(root, 'shadowrootmode') === 'closed' ? 'closed' : 'open');
    hidden(root, 'delegatesFocus', hasAttr.call(root, 'shadowrootdelegatesfocus'));
    hidden(root, 'slotAssignment', 'named');
    return root;
  }
  function arrived(node) {
    if (node.nodeType !== 1) return;
    eachElement(node, function (element) {
      var tag = element.localName;
      if (tag === 'script') runScript(element);
      else if (tag === 'link' || tag === 'iframe' || tag === 'style') loaded(element);
      else if (tag.indexOf('-') > 0) {
        if (!element.$def) upgrade(element);
        else react(element, 'connectedCallback');
      }
    }, true);
  }
  function gone(node) {
    // A customised built-in looks like any other element.
    eachElement(node, function (element) { if (element.$def) react(element, 'disconnectedCallback'); }, !builtins);
  }

  // `append('text', node)` and its family.
  function gather(nodes) {
    nodes = Array.from(nodes, function (node) { return node instanceof Node ? node : dom.createText(String(node)); });
    if (nodes.length === 1) return nodes[0];
    var fragment = dom.create('#fragment');
    nodes.forEach(function (node) { place(fragment, node, null); });
    return fragment;
  }
  // What `html` makes inside `context`: a row only in a table, and so on.
  function parse(html, context) {
    html = String(html);
    var fragment = dom.parse(html, context);
    // Scripts that come from markup do not run.
    if (/<script/i.test(html)) dom.byTag.call(fragment, 'script').forEach(function (s) { s.$ran = true; });
    return fragment;
  }
  function select(root, selector, first) {
    var found = dom.query.call(root, String(selector), first);
    if (found === undefined) throw domError('SyntaxError', "'" + selector + "' is not a valid selector");
    return first ? found : fixed(found);
  }

  var parentNode = {
    get children() {
      var self = this;
      return this.$children || (this.$children = live(HTMLCollection, function () { return dom.children.call(self); }));
    },
    get childElementCount() { return dom.children.call(this).length; },
    querySelector: function querySelector(selector) { return select(this, selector, true); },
    querySelectorAll: function querySelectorAll(selector) { return select(this, selector, false); },
    append: function append() { place(this, gather(arguments), null); },
    prepend: function prepend() { place(this, gather(arguments), dom.firstChild.call(this)); },
    replaceChildren: function replaceChildren() {
      var nodes = gather(arguments);
      clear(this);
      dom.setText.call(this, '');
      place(this, nodes, null);
    }
  };
  var byName = {
    getElementsByTagName: function getElementsByTagName(tag) {
      var self = this;
      tag = String(tag);
      return live(HTMLCollection, function () { return dom.byTag.call(self, tag); });
    },
    getElementsByTagNameNS: function getElementsByTagNameNS(_, tag) { return this.getElementsByTagName(tag); },
    getElementsByClassName: function getElementsByClassName(names) {
      var self = this;
      names = String(names);
      return live(HTMLCollection, function () { return dom.byClass.call(self, names); });
    }
  };
  var childNode = {
    remove: function remove() { take(this); },
    before: function before() { var parent = this.parentNode; if (parent) place(parent, gather(arguments), this); },
    after: function after() {
      var parent = this.parentNode, next = this.nextSibling, nodes = list.slice.call(arguments);
      while (next && nodes.indexOf(next) >= 0) next = next.nextSibling;
      if (parent) place(parent, gather(nodes), next);
    },
    replaceWith: function replaceWith() {
      var parent = this.parentNode, next = this.nextSibling, nodes = list.slice.call(arguments);
      if (!parent) return;
      while (next && nodes.indexOf(next) >= 0) next = next.nextSibling;
      if (nodes.indexOf(this) < 0) take(this);
      place(parent, gather(nodes), next);
    }
  };

  // ---- text ----
  class CharacterData extends Node {
    get data() { return dom.getData.call(this); }
    set data(value) { dom.setText.call(this, value === null ? '' : String(value)); }
    get length() { return this.data.length; }
    substringData(from, count) { return this.data.substr(from, count); }
    appendData(text) { this.data += text; }
    insertData(at, text) { this.replaceData(at, 0, text); }
    deleteData(at, count) { this.replaceData(at, count, ''); }
    replaceData(at, count, text) {
      var data = this.data;
      if (at > data.length) throw domError('IndexSizeError');
      this.data = data.slice(0, at) + text + data.slice(at + count);
    }
  }
  mix(CharacterData, childNode);
  natives(CharacterData, 'nextElementSibling previousElementSibling');
  class Text extends CharacterData {
    constructor(text) { return dom.createText(text === undefined ? '' : String(text)); }
    get wholeText() {
      var node = this, out = '';
      while (node.previousSibling && node.previousSibling.nodeType === 3) node = node.previousSibling;
      for (; node && node.nodeType === 3; node = node.nextSibling) out += node.data;
      return out;
    }
    get assignedSlot() { return slotOf(this); }
    splitText(at) {
      var rest = dom.createText(this.data.slice(at));
      this.data = this.data.slice(0, at);
      if (this.parentNode) place(this.parentNode, rest, this.nextSibling);
      return rest;
    }
  }
  class Comment extends CharacterData {
    constructor(text) { return dom.createComment(text === undefined ? '' : String(text)); }
  }
  class DocumentType extends Node {
    get name() { return dom.doctype.call(this, 'name'); }
    get nodeName() { return this.name; }
    get publicId() { return dom.doctype.call(this, 'public'); }
    get systemId() { return dom.doctype.call(this, 'system'); }
    get textContent() { return null; }
    set textContent(_) {}
    remove() { take(this); }
  }
  // The parser makes comments of these, so the classes only exist for pages
  // that extend them.
  class CDATASection extends Text {}
  class ProcessingInstruction extends CharacterData {}
  class Attr extends Node {
    get nodeType() { return 2; }
    get nodeName() { return this.name; }
    get localName() { return this.name; }
    get namespaceURI() { return null; }
    get prefix() { return null; }
    get specified() { return true; }
    get ownerElement() { return this.$element; }
    get value() { return this.$element ? this.$element.getAttribute(this.name) || '' : this.$value; }
    set value(value) {
      if (this.$element) this.$element.setAttribute(this.name, value);
      else this.$value = String(value);
    }
    get nodeValue() { return this.value; }
    set nodeValue(value) { this.value = value; }
    get textContent() { return this.value; }
    set textContent(value) { this.value = value; }
  }
  function attr(name, value, element) {
    var node = make(Attr);
    hidden(node, 'name', name);
    node.$value = value;
    node.$element = element;
    return node;
  }

  // ---- DOMTokenList ----
  class DOMTokenList {
    constructor() { illegal(); }
    get value() { return getAttr.call(this.$element, this.$attribute) || ''; }
    set value(value) { this.$element.setAttribute(this.$attribute, value); }
    get length() { return this.$tokens().length; }
    $tokens() { return Array.from(new Set(words(this.value))); }
    $write(tokens) {
      if (tokens.length || hasAttr.call(this.$element, this.$attribute)) this.value = tokens.join(' ');
    }
    item(index) { var token = this.$tokens()[index]; return token === undefined ? null : token; }
    contains(token) { return this.$tokens().indexOf(String(token)) >= 0; }
    add() {
      var tokens = this.$tokens();
      Array.from(arguments, valid).forEach(function (t) { if (tokens.indexOf(t) < 0) tokens.push(t); });
      this.$write(tokens);
    }
    remove() {
      var gone = Array.from(arguments, valid);
      this.$write(this.$tokens().filter(function (t) { return gone.indexOf(t) < 0; }));
    }
    toggle(token, force) {
      token = valid(token);
      var there = this.contains(token);
      if (there === (force === undefined ? !there : !!force)) return there;
      if (there) this.remove(token); else this.add(token);
      return !there;
    }
    replace(old, token) {
      var tokens = this.$tokens(), at = tokens.indexOf(valid(old));
      token = valid(token);
      if (at < 0) return false;
      tokens[at] = token;
      this.$write(Array.from(new Set(tokens)));
      return true;
    }
    supports(token) { return !(this.$attribute === 'rel') || /^(stylesheet|preload|modulepreload|icon)$/.test(token); }
    forEach(f, self) { this.$tokens().forEach(function (t, i) { f.call(self, t, i, this); }, this); }
    keys() { return this.$tokens().keys(); }
    values() { return this.$tokens().values(); }
    entries() { return this.$tokens().entries(); }
    toString() { return this.value; }
  }
  DOMTokenList.prototype[Symbol.iterator] = DOMTokenList.prototype.values;
  // shortcut: only the first 16 tokens can be read as `classList[n]`.
  for (var n = 0; n < 16; n += 1) (function (n) {
    getter(DOMTokenList, n, function () { return this.$tokens()[n]; });
  })(n);
  function valid(token) {
    token = String(token);
    if (!token) throw domError('SyntaxError', 'the token is empty');
    if (/[ \t\n\f\r]/.test(token)) throw domError('InvalidCharacterError', 'the token has white space');
    return token;
  }
  function tokens(Class, property, attribute) {
    getter(Class, property, function () {
      var cache = this.$tokenLists || (this.$tokenLists = {});
      if (!cache[property]) {
        var tokens = cache[property] = make(DOMTokenList);
        tokens.$element = this;
        tokens.$attribute = attribute;
      }
      return cache[property];
    }, function (value) { this.setAttribute(attribute, value); });
  }

  // ---- styles ----
  // Splits at a character, outside quotes and brackets.
  // One `split` over the whole text: reading it a character at a time copies it
  // each time, which a long style attribute makes quadratic.
  var CSS_MARKS = /(\\[^]|["'()\[\]{}; ])/;
  function splitCss(text, mark) {
    var out = [], part = '', depth = 0, quote = '';
    var tokens = text.split(CSS_MARKS);
    for (var i = 0; i < tokens.length; i += 1) {
      var c = tokens[i];
      if (c.length === 1) {
        if (quote) { if (c === quote) quote = ''; }
        else if (c === '"' || c === "'") quote = c;
        else if (c === '(' || c === '[' || c === '{') depth += 1;
        else if (c === ')' || c === ']' || c === '}') depth -= 1;
        else if (c === mark && !depth) { out.push(part); part = ''; continue; }
      }
      part += c;
    }
    out.push(part);
    return out;
  }
  function declarations(text) {
    var out = [], at = new Map();
    splitCss(text.replace(/\/\*[^]*?\*\//g, ''), ';').forEach(function (part) {
      var colon = part.indexOf(':');
      if (colon < 1) return;
      var name = part.slice(0, colon).trim(), value = part.slice(colon + 1).trim();
      if (name.slice(0, 2) !== '--') name = name.toLowerCase();
      var important = /\s*!\s*important$/i.exec(value);
      if (important) value = value.slice(0, important.index);
      // The last one wins, and takes its place in the order.
      if (at.has(name)) out[at.get(name)] = null;
      at.delete(name);
      if (value) { at.set(name, out.length); out.push([name, value, important ? 'important' : '']); }
    });
    return out.filter(Boolean);
  }
  function written(d) { return d[0] + ': ' + d[1] + (d[2] ? ' !important' : '') + ';'; }
  var SIDES = ['top', 'right', 'bottom', 'left'];
  // `margin: 1px 2px` seen as `margin-left`.
  function fromShorthand(all, name) {
    var box = /^(margin|padding|inset)-(top|right|bottom|left)$/.exec(name);
    if (!box) return '';
    var whole = all.filter(function (d) { return d[0] === box[1]; })[0];
    if (!whole) return '';
    var parts = splitCss(whole[1], ' ').filter(Boolean), at = SIDES.indexOf(box[2]);
    return parts[at] || parts[at % 2 && parts.length > 1 ? 1 : at === 2 ? 0 : parts.length > 1 ? 1 : 0] || '';
  }
  class CSSStyleDeclaration {
    constructor() { illegal(); }
    // What is declared, read again when the text it came from changes.
    $all() {
      var text = this.$text();
      if (this.$seen !== text) this.$keep(text, declarations(text), false);
      return this.$parsed;
    }
    // `ours`: the text is exactly how `all` is written, so one can be appended.
    $keep(text, all, ours) {
      var at = new Map();
      for (var i = 0; i < all.length; i += 1) at.set(all[i][0], i);
      this.$seen = text; this.$parsed = all; this.$at = at; this.$ours = ours;
    }
    get cssText() { return this.$all().map(written).join(' '); }
    set cssText(value) { this.$save(declarations(String(value))); }
    $save(all) {
      var text = all.map(written).join(' ');
      this.$store(text);
      this.$keep(this.$text(), all, this.$text() === text);
    }
    get length() { return this.$all().length; }
    get parentRule() { return null; }
    item(index) { var d = this.$all()[index]; return d ? d[0] : ''; }
    $name(name) { name = String(name); return name.slice(0, 2) === '--' ? name : name.toLowerCase(); }
    getPropertyValue(name) {
      name = this.$name(name);
      var all = this.$all();
      for (var i = 0; i < all.length; i += 1) if (all[i][0] === name) return all[i][1];
      return fromShorthand(all, name);
    }
    getPropertyPriority(name) {
      name = this.$name(name);
      var found = this.$all().filter(function (d) { return d[0] === name; })[0];
      return found ? found[2] : '';
    }
    setProperty(name, value, priority) {
      name = this.$name(name);
      value = value === null || value === undefined ? '' : String(value).trim();
      if (!value) { this.removeProperty(name); return; }
      if (/[;{}]/.test(splitCss(value, ';')[1] === undefined ? '' : ';')) return;
      var all = this.$all(), entry = [name, value, priority ? 'important' : ''], i = this.$at.get(name);
      if (i !== undefined) {
        if (all[i][1] === value && all[i][2] === entry[2]) return;
        all = all.slice();
        all[i] = entry;
        return this.$save(all);
      }
      if (!this.$ours || !all.length) return this.$save(all.concat([entry]));
      // A new name goes at the end: a script that sets thousands of custom
      // properties does not write the earlier ones again each time.
      var text = this.$seen + ' ' + written(entry);
      this.$store(text);
      if (this.$text() !== text) { this.$seen = undefined; return; }
      this.$at.set(name, all.length);
      all.push(entry);
      this.$seen = text;
    }
    removeProperty(name) {
      name = this.$name(name);
      var old = this.getPropertyValue(name), all = this.$all();
      var left = all.filter(function (d) { return d[0] !== name && d[0].indexOf(name + '-') !== 0; });
      if (left.length !== all.length) this.$save(left);
      return old;
    }
    [Symbol.iterator]() { return this.$all().map(function (d) { return d[0]; })[Symbol.iterator](); }
  }
  ('accent-color align-content align-items align-self all animation animation-delay animation-direction ' +
    'animation-duration animation-fill-mode animation-iteration-count animation-name animation-play-state ' +
    'animation-timing-function appearance aspect-ratio backdrop-filter backface-visibility background ' +
    'background-attachment background-blend-mode background-clip background-color background-image ' +
    'background-origin background-position background-position-x background-position-y background-repeat ' +
    'background-size border border-block border-bottom border-bottom-color border-bottom-left-radius ' +
    'border-bottom-right-radius border-bottom-style border-bottom-width border-collapse border-color ' +
    'border-image border-inline border-left border-left-color border-left-style border-left-width ' +
    'border-radius border-right border-right-color border-right-style border-right-width border-spacing ' +
    'border-style border-top border-top-color border-top-left-radius border-top-right-radius ' +
    'border-top-style border-top-width border-width bottom box-shadow box-sizing break-after break-before ' +
    'break-inside caption-side caret-color clear clip clip-path color color-scheme column-count column-fill ' +
    'column-gap column-rule column-span column-width columns contain container container-name container-type ' +
    'content content-visibility counter-increment counter-reset cursor direction display empty-cells fill ' +
    'fill-opacity fill-rule filter flex flex-basis flex-direction flex-flow flex-grow flex-shrink flex-wrap ' +
    'font font-family font-feature-settings font-kerning font-optical-sizing font-size font-stretch ' +
    'font-style font-variant font-variant-numeric font-variation-settings font-weight gap grid grid-area ' +
    'grid-auto-columns grid-auto-flow grid-auto-rows grid-column grid-column-end grid-column-gap ' +
    'grid-column-start grid-gap grid-row grid-row-end grid-row-gap grid-row-start grid-template ' +
    'grid-template-areas grid-template-columns grid-template-rows height hyphens image-rendering inset ' +
    'inset-block inset-inline isolation justify-content justify-items justify-self left letter-spacing ' +
    'line-break line-height list-style list-style-image list-style-position list-style-type margin ' +
    'margin-block margin-bottom margin-inline margin-inline-end margin-inline-start margin-left margin-right ' +
    'margin-top mask mask-image mask-position mask-repeat mask-size max-block-size max-height ' +
    'max-inline-size max-width min-height min-width mix-blend-mode object-fit object-position offset-path ' +
    'opacity order orphans outline outline-color outline-offset outline-style outline-width overflow ' +
    'overflow-anchor overflow-wrap overflow-x overflow-y overscroll-behavior padding padding-block ' +
    'padding-bottom padding-inline padding-inline-end padding-inline-start padding-left padding-right ' +
    'padding-top perspective perspective-origin place-content place-items place-self pointer-events position ' +
    'quotes resize right rotate row-gap scale scroll-behavior scroll-margin scroll-margin-top scroll-padding ' +
    'scroll-snap-align scroll-snap-type scrollbar-color scrollbar-gutter scrollbar-width shape-outside stroke ' +
    'stroke-dasharray stroke-dashoffset stroke-linecap stroke-linejoin stroke-opacity stroke-width tab-size ' +
    'table-layout text-align text-align-last text-decoration text-decoration-color text-decoration-line ' +
    'text-decoration-style text-decoration-thickness text-indent text-overflow text-rendering text-shadow ' +
    'text-size-adjust text-transform text-underline-offset text-wrap top touch-action transform ' +
    'transform-box transform-origin transform-style transition transition-delay transition-duration ' +
    'transition-property transition-timing-function translate unicode-bidi user-select vertical-align ' +
    'view-transition-name visibility white-space widows width will-change word-break word-spacing word-wrap ' +
    'writing-mode z-index zoom -webkit-animation -webkit-appearance -webkit-box-orient -webkit-box-shadow ' +
    '-webkit-font-smoothing -webkit-line-clamp -webkit-mask -webkit-mask-image ' +
    '-webkit-overflow-scrolling -webkit-tap-highlight-color -webkit-text-fill-color -webkit-text-size-adjust ' +
    '-webkit-transform -webkit-transition -webkit-user-select').split(' ').forEach(function (name) {
    var get = function () { return this.getPropertyValue(name); };
    var set = function (value) { this.setProperty(name, value); };
    getter(CSSStyleDeclaration, name, get, set);
    var property = camel(name);
    if (property !== name) getter(CSSStyleDeclaration, property, get, set);
    if (property.slice(0, 6) === 'Webkit') getter(CSSStyleDeclaration, 'w' + property.slice(1), get, set);
  });
  getter(CSSStyleDeclaration, 'cssFloat', function () { return this.getPropertyValue('float'); },
    function (value) { this.setProperty('float', value); });
  getter(CSSStyleDeclaration, 'float', function () { return this.getPropertyValue('float'); },
    function (value) { this.setProperty('float', value); });
  function styleOf(text, store) {
    var style = make(CSSStyleDeclaration);
    hidden(style, '$text', text);
    hidden(style, '$store', store);
    return style;
  }
  function inlineStyle(element) {
    if (!element.$style) {
      element.$style = styleOf(function () { return getAttr.call(element, 'style') || ''; },
        function (text) { element.setAttribute('style', text); });
    }
    return element.$style;
  }
  function getComputedStyle(element, pseudo) {
    if (!(element instanceof Element)) throw new TypeError('parameter 1 is not an Element');
    var style = styleOf(function () { return ''; }, function () {
      throw domError('NoModificationAllowedError', 'computed styles are read-only');
    });
    hidden(style, 'getPropertyValue', function (name) {
      if (pseudo && /^::?(before|after)$/.test(pseudo)) return name === 'content' ? 'none' : '';
      return dom.computed.call(element, style.$name(name));
    });
    return style;
  }

  // A sheet keeps its rules as the text nodes of its `<style>`.
  class CSSRule {
    constructor() { illegal(); }
    get cssText() { return this.$node.data; }
    get type() { return /^@media/i.test(this.cssText) ? 4 : /^@font-face/i.test(this.cssText) ? 5 : /^@(-\w+-)?keyframes/i.test(this.cssText) ? 7 : 1; }
    get parentStyleSheet() { return this.$sheet; }
    get parentRule() { return null; }
    get selectorText() { return this.type === 1 ? this.cssText.split('{')[0].trim() : undefined; }
    get conditionText() { return this.cssText.split('{')[0].replace(/^@\w+/, '').trim(); }
    get style() {
      var node = this.$node;
      return this.$style || (this.$style = styleOf(
        function () { var t = node.data; return t.slice(t.indexOf('{') + 1, t.lastIndexOf('}')); },
        function (text) { node.data = node.data.split('{')[0] + '{' + text + '}'; }));
    }
    get cssRules() { return []; }
  }
  // The top-level rules of a sheet, one text each.
  function rulesOf(text) {
    var out = [], from = 0, depth = 0, quote = '';
    text = text.replace(/\/\*[^]*?\*\//g, '');
    for (var i = 0; i < text.length; i += 1) {
      var c = text.charAt(i);
      if (c === '\\') i += 1;
      else if (quote) { if (c === quote) quote = ''; }
      else if (c === '"' || c === "'") quote = c;
      else if (c === '{') depth += 1;
      else if ((c === '}' && !--depth) || (c === ';' && !depth)) {
        var rule = text.slice(from, i + 1).trim();
        if (rule) out.push(rule);
        from = i + 1;
      }
    }
    return out;
  }
  class CSSStyleSheet {
    constructor() { this.$owner = dom.create('style'); this.$made = true; this.disabled = false; }
    get type() { return 'text/css'; }
    get href() { return this.$owner.localName === 'link' ? this.$owner.href : null; }
    get ownerNode() { return this.$made ? null : this.$owner; }
    get title() { return null; }
    get media() { return { mediaText: this.$owner.media || '', length: 0 }; }
    $nodes() {
      var nodes = dom.childNodes.call(this.$owner);
      if (this.$split !== nodes.length || nodes.length === 1) {
        var rules = rulesOf(dom.getText.call(this.$owner));
        if (rules.length !== nodes.length) {
          dom.setText.call(this.$owner, '');
          rules.forEach(function (rule) { dom.insert.call(this.$owner, dom.createText(rule), null); }, this);
          nodes = dom.childNodes.call(this.$owner);
        }
        this.$split = nodes.length;
      }
      return nodes;
    }
    get cssRules() {
      var sheet = this;
      var rules = this.$nodes().map(function (node) {
        var rule = make(CSSRule);
        rule.$node = node;
        rule.$sheet = sheet;
        return rule;
      });
      rules.item = function (i) { return rules[i] || null; };
      return rules;
    }
    get rules() { return this.cssRules; }
    insertRule(rule, index) {
      var nodes = this.$nodes();
      index = index >>> 0;
      if (index > nodes.length) throw domError('IndexSizeError', 'the index is past the end');
      dom.insert.call(this.$owner, dom.createText(String(rule)), nodes[index] || null);
      this.$split = nodes.length + 1;
      return index;
    }
    deleteRule(index) {
      var node = this.$nodes()[index];
      if (!node) throw domError('IndexSizeError');
      dom.remove.call(node);
      this.$split -= 1;
    }
    addRule(selector, style) { this.insertRule(selector + '{' + style + '}', this.$nodes().length); return -1; }
    removeRule(index) { this.deleteRule(index || 0); }
    replaceSync(text) { dom.setText.call(this.$owner, String(text)); this.$split = -1; }
    replace(text) { this.replaceSync(text); return Promise.resolve(this); }
  }
  function sheetOf(element) {
    if (!element.isConnected) return null;
    if (!element.$sheet) {
      var sheet = element.$sheet = make(CSSStyleSheet);
      sheet.$owner = element;
      sheet.disabled = false;
    }
    return element.$sheet;
  }
  var adopting = {
    get adoptedStyleSheets() { return this.$adopted || (this.$adopted = []); },
    set adoptedStyleSheets(sheets) {
      sheets = Array.from(sheets);
      var home = this === document ? document.head || document.documentElement : this;
      dom.adopt.call(home);
      sheets.forEach(function (sheet) { dom.adopt.call(home, sheet.$owner); });
      this.$adopted = sheets;
    }
  };

  // ---- boxes ----
  class DOMRectReadOnly {
    constructor(x, y, width, height) {
      this.x = x || 0; this.y = y || 0; this.width = width || 0; this.height = height || 0;
    }
    get left() { return Math.min(this.x, this.x + this.width); }
    get top() { return Math.min(this.y, this.y + this.height); }
    get right() { return Math.max(this.x, this.x + this.width); }
    get bottom() { return Math.max(this.y, this.y + this.height); }
    toJSON() {
      return { x: this.x, y: this.y, width: this.width, height: this.height, top: this.top, right: this.right,
        bottom: this.bottom, left: this.left };
    }
    static fromRect(r) { r = r || {}; return new this(r.x, r.y, r.width, r.height); }
  }
  class DOMRect extends DOMRectReadOnly {}
  class DOMPoint {
    constructor(x, y, z, q) { this.x = x || 0; this.y = y || 0; this.z = z || 0; this.w = q === undefined ? 1 : q; }
  }
  // Border box and padding box, from the top of the document.
  function box(element) { return dom.rect.call(element) || [0, 0, 0, 0, 0, 0, 0, 0]; }
  function isFixed(element) {
    for (var e = element; e; e = e.parentElement) if (dom.computed.call(e, 'position') === 'fixed') return true;
    return false;
  }
  function scrollTop() { return dom.view()[2]; }
  function textRects(node, from, to) {
    var flat = dom.textRects.call(node, from, to) || [], scroll = scrollTop(), out = [];
    for (var i = 0; i < flat.length; i += 4) {
      out.push(new DOMRect(flat[i], flat[i + 1] - scroll, flat[i + 2], flat[i + 3]));
    }
    return out;
  }
  // The text node and offset drawn at a point.
  function textAt(x, y) {
    var found = null;
    (function walk(node) {
      for (var c = node.firstChild; c && !found; c = c.nextSibling) {
        if (c.nodeType !== 3) walk(c);
        else if (textRects(c, 0, c.length).some(function (r) { return y >= r.top && y < r.bottom && x >= r.left && x < r.right; })) {
          for (var i = 0; i < c.length && !found; i++) {
            var r = textRects(c, i, i + 1)[0];
            if (r && y >= r.top && y < r.bottom && x >= r.left && x < r.right) found = [c, x < r.left + r.width / 2 ? i : i + 1];
          }
        }
      }
    })(dom.fromPoint(x, y) || document.body);
    return found;
  }
  function isViewport(element) { return element === document.documentElement || element === document.body; }
  function scrollBox(element, x, y) {
    var before = dom.scroller.call(element);
    if (!before) return;
    var after = dom.scroller.call(element, Math.round(Number(x) || 0), Math.round(Number(y) || 0));
    if (after[0] !== before[0] || after[1] !== before[1]) {
      later(function () { dispatch(element, new Event('scroll')); });
    }
  }
  function scrollPage(y) {
    y = Math.max(0, Math.min(Math.round(Number(y) || 0), dom.pageHeight() - dom.view()[1]));
    if (y === scrollTop()) return;
    dom.scrollTo(y);
    later(function () { dispatch(document, new Event('scroll', { bubbles: true })); });
  }

  // ---- Element ----
  // Names keep their capitals in SVG (`viewBox`) and MathML.
  function attrName(element, name) { return element.namespaceURI === HTML_NS ? lower(name) : String(name); }
  // Each attribute write of a page comes through here.
  function setAttr(element, name, value) {
    name = String(name);
    if (!name || /[\s\/>=]/.test(name)) throw domError('InvalidCharacterError', "'" + name + "' is not a valid name");
    changeAttr(element, attrName(element, name), String(value));
  }
  function changeAttr(element, name, value) {
    var def = element.$def, watched = def && def.watched.indexOf(name) >= 0;
    var old = watched ? getAttr.call(element, name) : null;
    if (value === null) dom.removeAttribute.call(element, name);
    else dom.setAttribute.call(element, name, name === 'src' ? web.inline(value) : value);
    if (watched) react(element, 'attributeChangedCallback', [name, old, value, null]);
    if (name === 'src' || name === 'href') changedSource(element, name);
  }
  class Element extends Node {
    get localName() { return dom.tag.call(this); }
    get tagName() { return dom.tag.call(this).toUpperCase(); }
    get prefix() { return null; }
    get namespaceURI() { return HTML_NS; }
    get id() { return getAttr.call(this, 'id') || ''; }
    set id(value) { setAttr(this, 'id', value); }
    get className() { return getAttr.call(this, 'class') || ''; }
    set className(value) { setAttr(this, 'class', value); }
    get attributes() {
      var self = this;
      return this.$attributes || (this.$attributes = live(NamedNodeMap, function () {
        return dom.attributes.call(self).map(function (pair) { return attr(pair[0], pair[1], self); });
      }, self));
    }
    getAttribute(name) { return getAttr.call(this, String(name)); }
    getAttributeNS(_, name) { return getAttr.call(this, String(name)); }
    setAttribute(name, value) {
      if (arguments.length < 2) throw new TypeError('2 arguments required');
      setAttr(this, name, value);
    }
    setAttributeNS(_, name, value) { setAttr(this, name, value); }
    hasAttribute(name) { return hasAttr.call(this, String(name)); }
    hasAttributeNS(_, name) { return hasAttr.call(this, String(name)); }
    hasAttributes() { return dom.attributes.call(this).length > 0; }
    removeAttribute(name) { if (hasAttr.call(this, String(name))) changeAttr(this, attrName(this, name), null); }
    removeAttributeNS(_, name) { this.removeAttribute(name); }
    toggleAttribute(name, force) {
      var there = hasAttr.call(this, String(name));
      if (there === (force === undefined ? !there : !!force)) return there;
      if (there) this.removeAttribute(name); else setAttr(this, name, '');
      return !there;
    }
    getAttributeNames() { return dom.attributes.call(this).map(function (pair) { return pair[0]; }); }
    getAttributeNode(name) { var value = this.getAttribute(name); return value === null ? null : attr(attrName(this, name), value, this); }
    getAttributeNodeNS(_, name) { return this.getAttributeNode(name); }
    setAttributeNode(node) {
      var old = this.getAttributeNode(node.name), value = node.value;
      node.$element = this;
      setAttr(this, node.name, value);
      return old;
    }
    setAttributeNodeNS(node) { return this.setAttributeNode(node); }
    removeAttributeNode(node) {
      node.$value = node.value;
      node.$element = null;
      this.removeAttribute(node.name);
      return node;
    }
    get innerHTML() { return dom.getHtml.call(this, false); }
    set innerHTML(html) {
      var target = this instanceof HTMLTemplateElement ? this.content : this;
      var fragment = parse(html === null ? '' : html, this);
      clear(target);
      dom.setText.call(target, '');
      place(target, fragment, null);
    }
    setHTMLUnsafe(html) { this.innerHTML = html; }
    getHTML() { return this.innerHTML; }
    get outerHTML() { return dom.getHtml.call(this, true); }
    set outerHTML(html) {
      var parent = this.parentNode;
      if (!parent) return;
      place(parent, parse(html, parent), this);
      take(this);
    }
    insertAdjacentHTML(where, html) {
      var context = /^(afterbegin|beforeend)$/i.test(where) ? this : this.parentNode;
      adjacent(this, where, parse(html, context === document.documentElement ? document.body : context));
    }
    insertAdjacentText(where, text) { adjacent(this, where, dom.createText(String(text))); }
    insertAdjacentElement(where, element) { return adjacent(this, where, element); }
    matches(selector) {
      var result = dom.matches.call(this, String(selector));
      if (result === undefined) throw domError('SyntaxError', "'" + selector + "' is not a valid selector");
      return result;
    }
    closest(selector) {
      var result = dom.closest.call(this, String(selector));
      if (result === undefined) throw domError('SyntaxError', "'" + selector + "' is not a valid selector");
      return result;
    }
    get slot() { return getAttr.call(this, 'slot') || ''; }
    set slot(value) { setAttr(this, 'slot', value); }
    get assignedSlot() { return slotOf(this); }
    get shadowRoot() { var root = shadowOf(this); return root && root.mode === 'open' ? root : null; }
    attachShadow(init) {
      if (!init || (init.mode !== 'open' && init.mode !== 'closed')) throw new TypeError('a mode is required');
      var root = shadowOf(this);
      if (root && !root.$declared) throw domError('NotSupportedError', 'the element already has a shadow root');
      if (root) {
        // One from the markup is given once, empty.
        root.$declared = false;
        root.innerHTML = '';
        return root;
      }
      root = this.$shadow = dom.shadow.call(this, true);
      hidden(root, 'mode', init.mode);
      hidden(root, 'delegatesFocus', !!init.delegatesFocus);
      hidden(root, 'slotAssignment', init.slotAssignment || 'named');
      return root;
    }
    getBoundingClientRect() {
      var b = box(this), scroll = scrollTop();
      return new DOMRect(b[0], b[1] - (scroll && !isFixed(this) ? scroll : 0), b[2], b[3]);
    }
    getClientRects() {
      var lines = dom.computed.call(this, 'display') === 'inline' ? textRects(this) : [];
      var rect = lines.length ? lines : dom.rect.call(this) ? [this.getBoundingClientRect()] : [];
      rect.item = function (i) { return rect[i] || null; };
      return rect;
    }
    get clientWidth() { return this === document.documentElement ? dom.view()[0] : box(this)[6]; }
    get clientHeight() { return this === document.documentElement ? dom.view()[1] : box(this)[7]; }
    get clientLeft() { var b = box(this); return b[4] - b[0]; }
    get clientTop() { var b = box(this); return b[5] - b[1]; }
    get scrollWidth() { return isViewport(this) ? dom.view()[0] : (dom.scroller.call(this) || [0, 0, box(this)[6]])[2]; }
    get scrollHeight() {
      if (isViewport(this)) return Math.max(dom.pageHeight(), dom.view()[1]);
      var own = dom.scroller.call(this);
      if (own) return own[3];
      var b = box(this), bottom = b[5] + b[7];
      dom.children.call(this).forEach(function (child) {
        var c = dom.rect.call(child);
        if (c) bottom = Math.max(bottom, c[1] + c[3]);
      });
      return bottom - b[5];
    }
    get scrollTop() { return isViewport(this) ? scrollTop() : (dom.scroller.call(this) || [0, 0])[1]; }
    set scrollTop(y) {
      if (isViewport(this)) scrollPage(y);
      else scrollBox(this, this.scrollLeft, y);
    }
    get scrollLeft() { return (dom.scroller.call(this) || [0])[0]; }
    set scrollLeft(x) { scrollBox(this, x, this.scrollTop); }
    scrollTo(x, y) {
      var to = typeof x === 'object' && x ? x : { left: x, top: y };
      if (to.top !== undefined) this.scrollTop = to.top;
      if (to.left !== undefined) this.scrollLeft = to.left;
    }
    scrollBy(x, y) {
      var by = typeof x === 'object' && x ? x : { left: x, top: y };
      this.scrollTo(this.scrollLeft + (by.left || 0), this.scrollTop + (by.top || 0));
    }
    scrollIntoView(options) {
      if (!dom.rect.call(this)) return;
      var b = box(this), view = dom.view(), block = options === false ? 'end' : (options && options.block) || 'start';
      if (block === 'nearest') {
        if (b[1] >= view[2] && b[1] + b[3] <= view[2] + view[1]) return;
        block = b[1] < view[2] ? 'start' : 'end';
      }
      for (var up = this.parentElement; up && !isViewport(up); up = up.parentElement) {
        if (dom.computed.call(up, 'overflow-y') === 'visible') continue;
        var inner = box(this), outer = box(up);
        up.scrollTop += block === 'end' ? inner[1] + inner[3] - outer[5] - outer[7] : inner[1] - outer[5];
      }
      b = box(this);
      scrollPage(block === 'end' ? b[1] + b[3] - view[1] : block === 'center' ? b[1] - (view[1] - b[3]) / 2 : b[1]);
    }
    checkVisibility() { return !!dom.rect.call(this) && dom.computed.call(this, 'visibility') === 'visible'; }
    animate(frames, options) { return new Animation(this, frames, options); }
    getAnimations() {
      var self = this;
      return Array.from(running).filter(function (a) { return a.$target === self; });
    }
    setPointerCapture() {}
    releasePointerCapture() {}
    hasPointerCapture() { return false; }
    requestFullscreen() { return Promise.reject(new TypeError('full screen is not available')); }
    requestPointerLock() {}
    dispatchEvent(event) {
      if (event instanceof Event && !event.$path && event.type === 'click') {
        event.isTrusted = false;
        return clicked(this, event);
      }
      return EventTarget.prototype.dispatchEvent.call(this, event);
    }
  }
  Element.prototype.scroll = Element.prototype.scrollTo;
  Element.prototype.webkitMatchesSelector = Element.prototype.msMatchesSelector = Element.prototype.matches;
  mix(Element, parentNode);
  mix(Element, byName);
  mix(Element, childNode);
  natives(Element, 'firstElementChild lastElementChild nextElementSibling previousElementSibling');
  tokens(Element, 'classList', 'class');
  tokens(Element, 'part', 'part');
  function adjacent(element, where, node) {
    switch (lower(where)) {
      case 'beforebegin': if (!element.parentNode) return null; return place(element.parentNode, node, element);
      case 'afterbegin': return place(element, node, element.firstChild);
      case 'beforeend': return place(element, node, null);
      case 'afterend': if (!element.parentNode) return null; return place(element.parentNode, node, element.nextSibling);
      default: throw domError('SyntaxError', "'" + where + "' is not a position");
    }
  }
  // Animations follow the frame clock, and ask for frames only while one runs.
  // shortcut: linear easing, and the frame is written to the element's inline
  // style (restored at the end unless `fill` keeps it).
  var running = new Set();
  function keyframes(frames) {
    if (!frames) return [];
    if (typeof frames.length === 'number') return Array.from(frames).slice(0, 1024);
    var out = [];
    Object.keys(frames).slice(0, 64).forEach(function (key) {
      var values = [].concat(frames[key]).slice(0, 1024);
      values.forEach(function (value, i) {
        var at = values.length < 2 ? 0 : Math.round(i * 1023 / (values.length - 1));
        (out[at] || (out[at] = {}))[key] = value;
      });
    });
    return out.filter(Boolean);
  }
  var NUMBERS = /-?(?:\d+\.?\d*|\.\d+)/g;
  // Numbers move when both values have the same words around them.
  function between(from, to, p) {
    from = String(from); to = String(to);
    var a = from.match(NUMBERS), b = to.match(NUMBERS), i = 0;
    if (!a || !b || from.replace(NUMBERS, '#') !== to.replace(NUMBERS, '#')) return p < 0.5 ? from : to;
    return to.replace(NUMBERS, function (n) {
      var start = +a[i];
      i += 1;
      return String(Math.round((start + (n - start) * p) * 1000) / 1000);
    });
  }
  class Animation extends EventTarget {
    constructor(target, frames, options) {
      super();
      var self = this;
      var timing = typeof options === 'number' ? { duration: options } : options || {};
      this.$target = target; this.$frames = keyframes(frames);
      this.$duration = Math.max(0, +timing.duration || 0);
      this.$delay = +timing.delay || 0;
      this.$iterations = timing.iterations === undefined ? 1 : Math.max(0, +timing.iterations || 0);
      this.$direction = timing.direction || 'normal';
      this.$fill = timing.fill || 'none';
      this.$saved = {};
      this.$last = null; this.$tick = null;
      this.id = timing.id || '';
      this.effect = { target: target, getTiming: function () { return timing; } };
      this.currentTime = 0; this.playbackRate = 1;
      this.onfinish = this.oncancel = null;
      this.ready = Promise.resolve(this);
      this.$promise();
      this.play();
    }
    $promise() {
      var self = this;
      this.finished = new Promise(function (resolve, reject) { self.$resolve = resolve; self.$reject = reject; });
      // A cancel nobody listens for is not the page's error.
      this.finished.catch(function () {});
    }
    $end() { return this.$delay + (this.$duration * this.$iterations || 0); }
    $write(key, value) {
      var style = this.$target.style;
      if (!(key in this.$saved)) this.$saved[key] = style[key];
      style[key] = value;
    }
    $restore() {
      for (var key in this.$saved) this.$target.style[key] = this.$saved[key];
      this.$saved = {};
    }
    $apply(time) {
      var frames = this.$frames, active = time - this.$delay;
      if (!this.$target.style || !frames.length) return;
      if (active < 0 && this.$fill !== 'backwards' && this.$fill !== 'both') return this.$restore();
      var whole = this.$duration ? Math.max(0, active) / this.$duration : this.$iterations;
      var done = whole >= this.$iterations;
      if (done) whole = this.$iterations;
      var round = Math.floor(whole), p = whole - round;
      if (done && p === 0 && whole > 0) { round -= 1; p = 1; }
      var back = this.$direction === 'reverse' || (this.$direction === 'alternate' && round % 2 === 1) ||
        (this.$direction === 'alternate-reverse' && round % 2 === 0);
      if (back) p = 1 - p;
      var n = frames.length;
      function offset(i) { var o = frames[i].offset; return o === undefined || o === null ? (n < 2 ? 1 : i / (n - 1)) : +o; }
      var i = 0;
      while (i < n - 2 && p >= offset(i + 1)) i += 1;
      var a = frames[i], b = frames[Math.min(i + 1, n - 1)];
      var span = offset(Math.min(i + 1, n - 1)) - offset(i);
      var local = span > 0 ? Math.min(1, Math.max(0, (p - offset(i)) / span)) : 1;
      for (var key in b) {
        if (key === 'offset' || key === 'easing' || key === 'composite') continue;
        this.$write(key, key in a ? between(a[key], b[key], local) : b[key]);
      }
    }
    $schedule() {
      var self = this;
      if (this.$tick !== null) return;
      this.$tick = w.requestAnimationFrame(function (now) {
        self.$tick = null;
        if (self.$state !== 'running') return;
        if (self.$last !== null) self.currentTime += (now - self.$last) * self.playbackRate;
        self.$last = now;
        var end = self.$end();
        var over = self.playbackRate < 0 ? self.currentTime <= 0 : self.currentTime >= end;
        if (over || !self.$target.isConnected) return self.finish();
        self.$apply(self.currentTime);
        self.$schedule();
      });
    }
    get playState() { return this.$state; }
    play() {
      if (this.$state === 'running') return;
      if (this.$state === 'finished') { this.currentTime = 0; this.$promise(); }
      this.$state = 'running'; this.$last = null;
      running.add(this);
      this.$apply(this.currentTime);
      this.$schedule();
    }
    pause() { this.$state = 'paused'; this.$apply(this.currentTime); }
    finish() {
      if (this.$state === 'finished') return;
      var self = this, end = this.$end();
      if (end === Infinity) throw domError('InvalidStateError', 'an endless animation cannot be finished');
      this.$state = 'finished';
      this.currentTime = this.playbackRate < 0 ? 0 : end;
      if (this.$fill === 'forwards' || this.$fill === 'both') this.$apply(this.currentTime);
      else { this.$restore(); running.delete(this); }
      this.$resolve(this);
      later(function () { var e = new Event('finish'); dispatch(self, e); });
    }
    cancel() {
      var self = this;
      if (this.$state === 'idle') return;
      this.$restore();
      running.delete(this);
      if (this.$state !== 'finished') {
        this.$reject(domError('AbortError', 'the animation was cancelled'));
        later(function () { dispatch(self, new Event('cancel')); });
      }
      this.$state = 'idle'; this.currentTime = 0;
      this.$promise();
    }
    reverse() { this.playbackRate = -this.playbackRate; this.play(); }
    updatePlaybackRate(rate) { this.playbackRate = +rate; }
    commitStyles() { this.$apply(this.currentTime); this.$saved = {}; }
    persist() {}
  }

  // ---- `on…` handlers and shared members ----
  var HANDLERS = ('abort animationcancel animationend animationiteration animationstart auxclick beforeinput ' +
    'beforetoggle blur cancel canplay canplaythrough change click close contextmenu copy cut dblclick drag ' +
    'dragend dragenter dragleave dragover dragstart drop durationchange emptied ended error focus formdata ' +
    'gotpointercapture input invalid keydown keypress keyup load loadeddata loadedmetadata loadstart ' +
    'lostpointercapture mousedown mouseenter mouseleave mousemove mouseout mouseover mouseup paste pause play ' +
    'playing pointercancel pointerdown pointerenter pointerleave pointermove pointerout pointerover pointerup ' +
    'progress ratechange reset resize scroll scrollend securitypolicyviolation seeked seeking select ' +
    'selectionchange selectstart slotchange stalled submit suspend timeupdate toggle ' +
    'transitioncancel transitionend transitionrun transitionstart volumechange waiting ' +
    'wheel').split(' ');
  var WINDOW_HANDLERS = ('afterprint beforeprint beforeunload hashchange languagechange message messageerror ' +
    'offline online pagehide pageshow popstate rejectionhandled storage unhandledrejection unload').split(' ');
  // A promise rejected with nobody listening; what to write among the errors.
  w.$iron_unhandled = function (promise, reason, handled) {
    var event = new w.PromiseRejectionEvent(handled ? 'rejectionhandled' : 'unhandledrejection',
      { promise: promise, reason: reason, cancelable: !handled });
    w.dispatchEvent(event);
    if (handled || event.defaultPrevented) return '';
    var message = 'Uncaught (in promise) ', at = '';
    try {
      message += String(reason);
      at = String(reason && reason.stack || '').split('\n').filter(function (line) { return /^\s*at /.test(line); })[0] || '';
    } catch (error) {}
    message += at ? ' ' + at.trim() : '';
    w.console.error(message);
    return message;
  };
  function compile(element, name) {
    var code = getAttr.call(element, name);
    if (code === null) return null;
    var cache = element.$compiled || (element.$compiled = {});
    if (!cache[name] || cache[name][0] !== code) {
      var handler = null;
      try { handler = new Function('event', code); } catch (error) { report(error, name); }
      cache[name] = [code, handler];
    }
    return cache[name][1];
  }
  function setHandler(target, type, handler) {
    var handlers = target.$handlers || (target.$handlers = {});
    handlers[type] = typeof handler === 'function' ? handler : null;
    var ears = target.$ears || (target.$ears = Object.create(null)), all = ears[type] || (ears[type] = []);
    // It keeps its turn among the listeners from the first time it is set.
    if (!all.some(function (entry) { return entry.handler; })) {
      var first = target instanceof Element && hasAttr.call(target, 'on' + type);
      all[first ? 'unshift' : 'push']({ handler: true, capture: false });
    }
  }
  function handlers(Class) {
    HANDLERS.forEach(function (type) {
      var name = 'on' + type;
      getter(Class, name, function () {
        if (this.$handlers && this.$handlers[type] !== undefined) return this.$handlers[type];
        return this instanceof Element ? compile(this, name) : null;
      }, function (handler) { setHandler(this, type, handler); });
    });
  }
  // Properties that mirror an attribute: `name` or `property:attribute`.
  function reflect(Class, kind, names) {
    names.split(' ').forEach(function (name) {
      var parts = name.split(':'), property = parts[0], attribute = parts[1] || lower(property), get, set;
      if (kind === 'text') {
        get = function () { return getAttr.call(this, attribute) || ''; };
        set = function (value) { setAttr(this, attribute, value); };
      } else if (kind === 'flag') {
        get = function () { return hasAttr.call(this, attribute); };
        set = function (value) { if (value) setAttr(this, attribute, ''); else this.removeAttribute(attribute); };
      } else if (kind === 'url') {
        get = function () { var value = getAttr.call(this, attribute); return value === null ? '' : resolve(value); };
        set = function (value) { setAttr(this, attribute, value); };
      } else {
        // The kind is the number it has without the attribute.
        get = function () { var value = parseInt(getAttr.call(this, attribute), 10); return isNaN(value) ? kind : value; };
        set = function (value) { setAttr(this, attribute, parseInt(value, 10) || 0); };
      }
      getter(Class, property, get, set);
    });
  }
  function resolve(url) {
    try { return new URL(url, document.baseURI).href; } catch (error) { return url; }
  }
  var shared = {
    get style() { return inlineStyle(this); },
    set style(value) { this.style.cssText = value; },
    get dataset() {
      var element = this;
      function name(key) { return 'data-' + kebab(String(key)); }
      return this.$dataset || (this.$dataset = new Proxy(make(DOMStringMap), {
        get: function (target, key) {
          if (typeof key !== 'string') return target[key];
          var value = getAttr.call(element, name(key));
          return value === null ? target[key] : value;
        },
        set: function (_, key, value) { setAttr(element, name(key), value); return true; },
        has: function (target, key) { return typeof key === 'string' && hasAttr.call(element, name(key)); },
        deleteProperty: function (_, key) { element.removeAttribute(name(key)); return true; },
        ownKeys: function () {
          return element.getAttributeNames().filter(function (n) { return n.slice(0, 5) === 'data-'; })
            .map(function (n) { return camel(n.slice(5)); });
        },
        getOwnPropertyDescriptor: function (_, key) {
          var value = typeof key === 'string' ? getAttr.call(element, name(key)) : null;
          return value === null ? undefined : { value: value, writable: true, enumerable: true, configurable: true };
        }
      }));
    },
    get tabIndex() {
      var value = parseInt(getAttr.call(this, 'tabindex'), 10);
      return isNaN(value) ? (isFocusable(this) ? 0 : -1) : value;
    },
    set tabIndex(value) { setAttr(this, 'tabindex', value); },
    focus: function focus() { if (isFocusable(this) && this.isConnected) moveFocus(this); },
    blur: function blur() { if (focused === this) moveFocus(null); }
  };
  class DOMStringMap { constructor() { illegal(); } }

  // ---- focus ----
  var focused = null;
  function isFocusable(element) {
    if (hasAttr.call(element, 'tabindex')) return true;
    switch (dom.tag.call(element)) {
      case 'input': case 'button': case 'select': case 'textarea': return !hasAttr.call(element, 'disabled');
      case 'a': case 'area': return hasAttr.call(element, 'href');
      case 'iframe': case 'summary': return true;
      default: return element.isContentEditable;
    }
  }
  function moveFocus(to, hosted) {
    var from = focused;
    if (from === to) return;
    focused = to;
    function tell(target, type, bubbles, other) {
      dispatch(target, new w.FocusEvent(type, { bubbles: bubbles, composed: true, relatedTarget: other }), hosted);
    }
    if (from) { tell(from, 'blur', false, to); tell(from, 'focusout', true, to); }
    if (to && focused === to) { tell(to, 'focus', false, from); tell(to, 'focusin', true, from); }
  }

  // ---- HTMLElement and custom elements ----
  var definitions = new Map(), byConstructor = new Map(), waiting = new Map(), upgrading = [], customs = 0;
  var builtins = 0;
  class HTMLElement extends Element {
    constructor() {
      var def = byConstructor.get(new.target);
      if (!def) illegal();
      var element = upgrading[upgrading.length - 1];
      if (element && element.$def === def && !element.$built) {
        element.$built = true;
        return element;
      }
      element = dom.create(def.tag);
      element.$def = def;
      element.$built = true;
      if (def.tag !== def.name) dom.setAttribute.call(element, 'is', def.name);
      dom.defined.call(element);
      Object.setPrototypeOf(element, new.target.prototype);
      return element;
    }
    get innerText() { return dom.rect.call(this) ? visibleText(this) : this.textContent; }
    set innerText(value) {
      var parts = String(value).split(/\r\n|\r|\n/), nodes = [];
      parts.forEach(function (part, i) {
        if (i) nodes.push(dom.create('br'));
        if (part) nodes.push(part);
      });
      this.replaceChildren.apply(this, nodes);
    }
    get outerText() { return this.innerText; }
    get offsetWidth() { return box(this)[2]; }
    get offsetHeight() { return box(this)[3]; }
    get offsetParent() {
      if (!dom.rect.call(this) || this === document.body || dom.computed.call(this, 'position') === 'fixed') return null;
      for (var e = this.parentElement; e; e = e.parentElement) {
        if (e === document.body || dom.computed.call(e, 'position') !== 'static') return e;
      }
      return null;
    }
    get offsetLeft() { var p = this.offsetParent; return box(this)[0] - (p && p !== document.body ? box(p)[4] : 0); }
    get offsetTop() { var p = this.offsetParent; return box(this)[1] - (p && p !== document.body ? box(p)[5] : 0); }
    get isContentEditable() {
      for (var e = this; e; e = e.parentElement) {
        var value = getAttr.call(e, 'contenteditable');
        if (value !== null) return value.toLowerCase() !== 'false';
      }
      return false;
    }
    get contentEditable() { var value = getAttr.call(this, 'contenteditable'); return value === null ? 'inherit' : value || 'true'; }
    set contentEditable(value) { setAttr(this, 'contenteditable', value); }
    get draggable() { return getAttr.call(this, 'draggable') === 'true'; }
    set draggable(value) { setAttr(this, 'draggable', !!value); }
    get spellcheck() { return getAttr.call(this, 'spellcheck') !== 'false'; }
    set spellcheck(value) { setAttr(this, 'spellcheck', !!value); }
    get translate() { return getAttr.call(this, 'translate') !== 'no'; }
    set translate(value) { setAttr(this, 'translate', value ? 'yes' : 'no'); }
    get popover() { return getAttr.call(this, 'popover'); }
    set popover(value) { if (value === null) this.removeAttribute('popover'); else setAttr(this, 'popover', value); }
    showPopover() {
      if (!hasAttr.call(this, 'popover')) throw domError('NotSupportedError', 'not a popover');
      if (!this.isConnected) throw domError('InvalidStateError', 'the popover is not in the document');
      if (hasAttr.call(this, 'iron-popover-open') || !toggling(this, true)) return;
      var self = this;
      if (isAuto(this)) autos.slice().forEach(function (other) { if (!other.contains(self)) other.hidePopover(); });
      if (isAuto(this)) autos.push(this);
      this.setAttribute('iron-popover-open', '');
    }
    hidePopover() {
      if (!hasAttr.call(this, 'popover')) throw domError('NotSupportedError', 'not a popover');
      if (!hasAttr.call(this, 'iron-popover-open')) return;
      toggling(this, false);
      var at = autos.indexOf(this);
      if (at >= 0) autos.splice(at, 1);
      this.removeAttribute('iron-popover-open');
    }
    togglePopover(force) {
      var open = hasAttr.call(this, 'iron-popover-open');
      if (force === undefined ? !open : force && !open) this.showPopover();
      else if (open && !force) this.hidePopover();
      return hasAttr.call(this, 'iron-popover-open');
    }
    click() {
      if (hasAttr.call(this, 'disabled')) return;
      clicked(this, new w.PointerEvent('click', { bubbles: true, cancelable: true, composed: true, view: w, detail: 1 }));
    }
    attachInternals() {
      return { shadowRoot: shadowOf(this) || null, form: closestForm(this), states: new Set(), willValidate: true,
        validity: validityOf(''), validationMessage: '', labels: fixed([]),
        setFormValue: function () {}, setValidity: function () {},
        checkValidity: function () { return true; }, reportValidity: function () { return true; } };
    }
  }
  mix(HTMLElement, shared);
  handlers(HTMLElement);
  reflect(HTMLElement, 'text', 'title lang dir accessKey nonce enterKeyHint inputMode autocapitalize');
  reflect(HTMLElement, 'flag', 'hidden inert autofocus');
  // An ARIA attribute that is not there reads as null.
  ('role atomic autoComplete busy checked colCount colIndex colSpan current description disabled expanded ' +
    'hasPopup hidden invalid keyShortcuts label level live modal multiLine multiSelectable orientation placeholder ' +
    'posInSet pressed readOnly relevant required roleDescription rowCount rowIndex rowSpan selected setSize sort ' +
    'valueMax valueMin valueNow valueText').split(' ').forEach(function (name) {
    var attribute = name === 'role' ? name : 'aria-' + name.toLowerCase();
    var property = name === 'role' ? name : 'aria' + name.charAt(0).toUpperCase() + name.slice(1);
    Object.defineProperty(Element.prototype, property, { configurable: true, enumerable: true,
      get: function () { return getAttr.call(this, attribute); },
      set: function (value) { changeAttr(this, attribute, value === null ? null : String(value)); } });
  });
  // The open `popover=auto` elements, oldest first: a click elsewhere or
  // Escape closes them.
  var autos = [];
  function isAuto(element) { return /^(auto)?$/i.test(getAttr.call(element, 'popover') || ''); }
  // Says so before it happens; opening can be refused.
  function toggling(element, open) {
    var states = { oldState: open ? 'closed' : 'open', newState: open ? 'open' : 'closed' };
    var before = new w.ToggleEvent('beforetoggle', { oldState: states.oldState, newState: states.newState, cancelable: open });
    if (!dispatch(element, before)) return false;
    later(function () { dispatch(element, new w.ToggleEvent('toggle', states)); });
    return true;
  }
  function escaped() {
    var popover = autos[autos.length - 1];
    if (popover) return popover.hidePopover();
    var modals = document.querySelectorAll('dialog:modal'), dialog = modals[modals.length - 1];
    if (dialog) dialog.requestClose();
  }
  function fireToggle(element, open) {
    var states = { oldState: open ? 'closed' : 'open', newState: open ? 'open' : 'closed' };
    dispatch(element, new w.ToggleEvent('beforetoggle', states));
    later(function () { dispatch(element, new w.ToggleEvent('toggle', states)); });
  }
  // Text as it reads on the page.
  function visibleText(element) {
    var out = '';
    (function walk(node) {
      dom.childNodes.call(node).forEach(function (child) {
        if (child.nodeType === 3) {
          var text = dom.getData.call(child).replace(/[ \t\n\r\f]+/g, ' ');
          out += /(^|\s)$/.test(out) ? text.replace(/^ /, '') : text;
        } else if (child.nodeType === 1) {
          if (dom.tag.call(child) === 'br') { out += '\n'; return; }
          var display = dom.computed.call(child, 'display');
          if (display === 'none') return;
          var block = !/^inline|^table-cell/.test(display);
          if (block && out && !/\n$/.test(out)) out = out.replace(/ $/, '') + '\n';
          walk(child);
          if (display === 'table-cell' && child.nextElementSibling) out += '\t';
          if (block && out && !/\n$/.test(out)) out = out.replace(/ $/, '') + '\n';
        }
      });
    })(element);
    return out.trim();
  }

  function react(element, callback, args) {
    var f = element.$def.callbacks[callback];
    if (!f) return;
    try { f.apply(element, args || []); } catch (error) { report(error, callback); }
  }
  function definitionOf(element) {
    var def = definitions.get(getAttr.call(element, 'is') || dom.tag.call(element));
    return def && def.tag === dom.tag.call(element) ? def : null;
  }
  function upgrade(element) {
    var def = element.$def ? null : definitionOf(element);
    if (!def) return;
    element.$def = def;
    Object.setPrototypeOf(element, def.constructor.prototype);
    upgrading.push(element);
    try {
      new def.constructor();
      dom.defined.call(element);
    } catch (error) { report(error, def.name); }
    upgrading.pop();
    dom.attributes.call(element).forEach(function (pair) {
      if (def.watched.indexOf(pair[0]) >= 0) react(element, 'attributeChangedCallback', [pair[0], null, pair[1], null]);
    });
    if (element.isConnected) react(element, 'connectedCallback');
  }
  class CustomElementRegistry {
    define(name, constructor, options) {
      name = String(name);
      if (typeof constructor !== 'function') throw new TypeError('the constructor is not a function');
      if (!/^[a-z][^A-Z\s\/>]*-[^A-Z\s\/>]*$/.test(name)) throw domError('SyntaxError', "'" + name + "' is not a valid name");
      if (definitions.has(name) || byConstructor.has(constructor)) {
        throw domError('NotSupportedError', "'" + name + "' has already been defined");
      }
      var prototype = constructor.prototype, callbacks = {};
      ['connectedCallback', 'disconnectedCallback', 'adoptedCallback', 'attributeChangedCallback',
        'formAssociatedCallback'].forEach(function (key) { callbacks[key] = prototype[key]; });
      var watched = callbacks.attributeChangedCallback ? Array.from(constructor.observedAttributes || [], lower) : [];
      var def = { name: name, tag: (options && options.extends) || name, constructor: constructor,
        callbacks: callbacks, watched: watched };
      definitions.set(name, def);
      byConstructor.set(constructor, def);
      customs += 1;
      if (def.tag !== def.name) builtins += 1;
      eachElement(document, function (element) { if (dom.tag.call(element) === def.tag) upgrade(element); });
      if (waiting.has(name)) { waiting.get(name).resolve(constructor); waiting.delete(name); }
    }
    get(name) { var def = definitions.get(String(name)); return def && def.constructor; }
    getName(constructor) { var def = byConstructor.get(constructor); return def ? def.name : null; }
    whenDefined(name) {
      name = String(name);
      if (definitions.has(name)) return Promise.resolve(definitions.get(name).constructor);
      if (!waiting.has(name)) waiting.set(name, Promise.withResolvers());
      return waiting.get(name).promise;
    }
    upgrade(root) { eachElement(root, upgrade); }
  }
  function createElement(tag, options) {
    tag = lower(tag);
    if (!/^[^\s\/>=<\0]+$/.test(tag) || /^[-0-9.]/.test(tag)) throw domError('InvalidCharacterError', "'" + tag + "' is not a valid name");
    var is = options && (typeof options === 'string' ? options : options.is);
    var def = customs && definitions.get(is || tag);
    if (def && def.tag === tag) {
      try { return new def.constructor(); } catch (error) { report(error, tag); }
    }
    var element = dom.create(tag);
    if (is) dom.setAttribute.call(element, 'is', String(is));
    return element;
  }

  // ---- fragments and shadow trees ----
  class DocumentFragment extends Node {
    constructor() { return dom.create('#fragment'); }
    getElementById(id) { return dom.getElementById.call(this, String(id)); }
  }
  mix(DocumentFragment, parentNode);
  natives(DocumentFragment, 'firstElementChild lastElementChild');
  class ShadowRoot extends DocumentFragment {
    constructor() { illegal(); }
    get host() { return dom.inside.call(this); }
    get innerHTML() { return dom.getHtml.call(this, false); }
    set innerHTML(html) {
      var fragment = parse(html, this.host);
      clear(this);
      dom.setText.call(this, '');
      place(this, fragment, null);
    }
    get activeElement() { return focused && this.contains(focused) ? focused : null; }
    get styleSheets() { return sheetsIn(this); }
    elementFromPoint(x, y) { return document.elementFromPoint(x, y); }
    getSelection() { return selection; }
    getAnimations() { return Array.from(running); }
    $up(event) { return event.composed ? this.host : null; }
  }
  Object.defineProperty(ShadowRoot.prototype, '$opaque', { value: true });
  mix(ShadowRoot, adopting);
  function slotOf(node) {
    var shadow = node.parentNode && shadowOf(node.parentNode);
    if (!shadow) return null;
    var name = node.nodeType === 1 ? node.slot : '';
    return dom.byTag.call(shadow, 'slot').filter(function (slot) { return slot.name === name; })[0] || null;
  }
  function assigned(slot, options) {
    var root = dom.root.call(slot);
    var nodes = root instanceof ShadowRoot ? dom.childNodes.call(root.host).filter(function (node) {
      return node.nodeType !== 8 && slotOf(node) === slot;
    }) : [];
    return !nodes.length && options && options.flatten ? dom.childNodes.call(slot) : nodes;
  }

  // ---- the elements of HTML ----
  var classes = {}, prototypes = {};
  function html(name, tags, members, Base) {
    var Class = { [name]: class extends (Base || HTMLElement) {} }[name];
    Object.defineProperty(Class, 'name', { value: name, configurable: true });
    if (members) mix(Class, members);
    classes[name] = Class;
    words(tags).forEach(function (tag) { prototypes[tag] = Class.prototype; });
    return Class;
  }
  ('abbr acronym address article aside b basefont bdi bdo big center cite code dd dfn dt em figcaption figure ' +
    'footer header hgroup i kbd main mark nav nobr noframes noscript plaintext rp rt ruby s samp search section ' +
    'small strike strong sub summary sup tt u var wbr').split(' ').forEach(function (tag) {
    prototypes[tag] = HTMLElement.prototype;
  });
  prototypes['*'] = HTMLElement.prototype;
  html('HTMLUnknownElement', '?');
  html('HTMLHtmlElement', 'html');
  html('HTMLHeadElement', 'head');
  html('HTMLBodyElement', 'body');
  html('HTMLTitleElement', 'title', {
    get text() { return this.textContent; }, set text(value) { this.textContent = value; }
  });
  html('HTMLDivElement', 'div');
  html('HTMLSpanElement', 'span');
  html('HTMLParagraphElement', 'p');
  html('HTMLHeadingElement', 'h1 h2 h3 h4 h5 h6');
  html('HTMLPreElement', 'pre listing xmp');
  html('HTMLBRElement', 'br');
  html('HTMLHRElement', 'hr');
  html('HTMLDListElement', 'dl');
  html('HTMLUListElement', 'ul');
  html('HTMLPictureElement', 'picture');
  html('HTMLDataListElement', 'datalist', { get options() { return this.getElementsByTagName('option'); } });
  reflect(html('HTMLBaseElement', 'base'), 'text', 'target');
  reflect(classes.HTMLBaseElement, 'url', 'href');
  reflect(html('HTMLMetaElement', 'meta'), 'text', 'name content httpEquiv:http-equiv media');
  reflect(html('HTMLOListElement', 'ol'), 1, 'start');
  reflect(classes.HTMLOListElement, 'flag', 'reversed');
  reflect(html('HTMLLIElement', 'li'), 0, 'value');
  reflect(html('HTMLQuoteElement', 'blockquote q'), 'url', 'cite');
  reflect(html('HTMLModElement', 'ins del'), 'text', 'dateTime');
  reflect(html('HTMLTimeElement', 'time'), 'text', 'dateTime');
  reflect(html('HTMLDataElement', 'data'), 'text', 'value');
  reflect(html('HTMLMapElement', 'map', { get areas() { return this.getElementsByTagName('area'); } }), 'text', 'name');
  reflect(html('HTMLSourceElement', 'source'), 'text', 'type srcset sizes media');
  reflect(classes.HTMLSourceElement, 'url', 'src');
  // shortcut: captions never load, so a track has no cues, until media plays.
  class TextTrack extends EventTarget {
    constructor(kind, label, language) { super(); Object.assign(this, { kind: kind, label: label, language: language, mode: 'disabled', id: '' }); }
    get cues() { return null; }
    get activeCues() { return null; }
    addCue() {}
    removeCue() {}
  }
  reflect(html('HTMLTrackElement', 'track', {
    get track() {
      if (!this.$track) hidden(this, '$track', new TextTrack(this.kind || 'subtitles', this.label, this.srclang));
      return this.$track;
    },
    get readyState() { return 0; }
  }), 'text', 'kind label srclang');
  reflect(html('HTMLEmbedElement', 'embed'), 'text', 'type width height');
  reflect(html('HTMLObjectElement', 'object'), 'text', 'type data width height');
  reflect(html('HTMLDetailsElement', 'details'), 'flag', 'open');
  reflect(classes.HTMLDetailsElement, 'text', 'name');
  html('HTMLMenuElement', 'menu');
  html('HTMLLegendElement', 'legend', { get form() { return closestForm(this); } });
  reflect(html('HTMLSlotElement', 'slot', {
    assignedNodes: function assignedNodes(options) { return assigned(this, options); },
    assignedElements: function assignedElements(options) {
      return assigned(this, options).filter(function (node) { return node.nodeType === 1; });
    },
    assign: function assign() {}
  }), 'text', 'name');
  var HTMLTemplateElement = html('HTMLTemplateElement', 'template', { get content() { return dom.content.call(this); } });
  html('HTMLDialogElement', 'dialog', {
    get returnValue() { return this.$returned || ''; }, set returnValue(value) { this.$returned = String(value); },
    show: function show() { this.open = true; },
    showModal: function showModal() {
      if (this.open) throw domError('InvalidStateError', 'the dialog is already open');
      this.open = true;
      this.setAttribute('iron-modal', '');
    },
    requestClose: function requestClose(value) {
      if (this.open && dispatch(this, new Event('cancel', { cancelable: true }), true)) this.close(value);
    },
    close: function close(value) {
      this.removeAttribute('iron-modal');
      var self = this;
      if (!this.open) return;
      this.open = false;
      if (value !== undefined) this.returnValue = value;
      later(function () { dispatch(self, new Event('close')); });
    }
  });
  reflect(classes.HTMLDialogElement, 'flag', 'open');

  // Tables.
  reflect(html('HTMLTableCellElement', 'td th', {
    get cellIndex() {
      var row = this.parentElement;
      return row && row.cells ? Array.from(row.cells).indexOf(this) : -1;
    }
  }), 1, 'colSpan rowSpan');
  reflect(classes.HTMLTableCellElement, 'text', 'scope headers abbr');
  function childrenOf(element, tags) {
    return live(HTMLCollection, function () {
      return dom.children.call(element).filter(function (child) { return tags.indexOf(dom.tag.call(child)) >= 0; });
    });
  }
  function insertAt(parent, rows, tag, index) {
    index = index === undefined ? -1 : index;
    if (index < -1 || index > rows.length) throw domError('IndexSizeError');
    return place(parent, dom.create(tag), index < 0 ? null : rows[index] || null);
  }
  function deleteAt(rows, index) {
    var row = rows[index < 0 ? rows.length - 1 : index];
    if (!row) throw domError('IndexSizeError');
    take(row);
  }
  html('HTMLTableRowElement', 'tr', {
    get cells() { return childrenOf(this, ['td', 'th']); },
    get rowIndex() { var table = this.closest('table'); return table ? Array.from(table.rows).indexOf(this) : -1; },
    get sectionRowIndex() { return Array.from(childrenOf(this.parentElement, ['tr'])).indexOf(this); },
    insertCell: function insertCell(index) { return insertAt(this, this.cells, 'td', index); },
    deleteCell: function deleteCell(index) { deleteAt(this.cells, index); }
  });
  html('HTMLTableSectionElement', 'tbody thead tfoot', {
    get rows() { return childrenOf(this, ['tr']); },
    insertRow: function insertRow(index) { return insertAt(this, this.rows, 'tr', index); },
    deleteRow: function deleteRow(index) { deleteAt(this.rows, index); }
  });
  html('HTMLTableColElement', 'col colgroup');
  html('HTMLTableCaptionElement', 'caption');
  function section(tag) {
    return function () {
      return dom.children.call(this).filter(function (child) { return dom.tag.call(child) === tag; })[0] || null;
    };
  }
  var HTMLTableElement = html('HTMLTableElement', 'table', {
    get tBodies() { return childrenOf(this, ['tbody']); },
    get rows() {
      var table = this;
      return live(HTMLCollection, function () {
        return dom.byTag.call(table, 'tr').filter(function (row) { return row.closest('table') === table; });
      });
    },
    insertRow: function insertRow(index) {
      var rows = this.rows;
      if (index === undefined || index < 0 || index === rows.length) {
        var bodies = this.tBodies;
        return place(bodies[bodies.length - 1] || this.createTBody(), dom.create('tr'), null);
      }
      return place(rows[index].parentNode, dom.create('tr'), rows[index]);
    },
    deleteRow: function deleteRow(index) { deleteAt(this.rows, index); },
    createTBody: function createTBody() { return place(this, dom.create('tbody'), null); }
  });
  [['tHead', 'thead'], ['tFoot', 'tfoot'], ['caption', 'caption']].forEach(function (pair) {
    var get = section(pair[1]), name = pair[0].charAt(0).toUpperCase() + pair[0].slice(1);
    getter(HTMLTableElement, pair[0], get);
    HTMLTableElement.prototype['create' + name] = function () {
      return get.call(this) || place(this, dom.create(pair[1]), pair[1] === 'tfoot' ? null : this.firstChild);
    };
    HTMLTableElement.prototype['delete' + name] = function () { var part = get.call(this); if (part) take(part); };
  });

  // Links: the parts of `href` through `URL`.
  function urlParts(Class) {
    ['protocol', 'username', 'password', 'host', 'hostname', 'port', 'pathname', 'search', 'hash'].forEach(function (part) {
      getter(Class, part, function () {
        try { return new URL(this.href)[part]; } catch (error) { return part === 'protocol' ? ':' : ''; }
      }, function (value) {
        try { var url = new URL(this.href); url[part] = value; this.href = url.href; } catch (error) { /* not a URL */ }
      });
    });
    getter(Class, 'origin', function () { try { return new URL(this.href).origin; } catch (error) { return ''; } });
    Class.prototype.toString = function () { return this.href; };
  }
  html('HTMLAnchorElement', 'a', {
    get text() { return this.textContent; }, set text(value) { this.textContent = value; }
  });
  html('HTMLAreaElement', 'area');
  [classes.HTMLAnchorElement, classes.HTMLAreaElement].forEach(function (Class) {
    reflect(Class, 'url', 'href');
    reflect(Class, 'text', 'target download rel hreflang type ping referrerPolicy alt coords shape name');
    tokens(Class, 'relList', 'rel');
    urlParts(Class);
  });

  // What loads something.
  html('HTMLImageElement', 'img image', {
    get width() { return imageSize(this, 'width', 2); }, set width(value) { setAttr(this, 'width', value); },
    get height() { return imageSize(this, 'height', 3); }, set height(value) { setAttr(this, 'height', value); },
    get naturalWidth() { return imageSize(this, 'width', 2); },
    get naturalHeight() { return imageSize(this, 'height', 3); },
    get complete() { return !this.$loading; },
    get currentSrc() { return this.src; },
    get x() { return box(this)[0]; },
    get y() { return box(this)[1]; },
    decode: function decode() {
      var image = this;
      return new Promise(function (resolve, reject) {
        if (!image.$loading && dom.canvas.call(image, 'source')) return resolve();
        (image.$decoding || (image.$decoding = [])).push([resolve, reject]);
        fetchPicture(image);
      });
    }
  });
  function imageSize(image, name, at) {
    var decoded = dom.canvas.call(image, 'source');
    if (decoded) return decoded[at - 2];
    var value = parseInt(getAttr.call(image, name), 10);
    return isNaN(value) ? box(image)[at] : value;
  }
  reflect(classes.HTMLImageElement, 'url', 'src');
  reflect(classes.HTMLImageElement, 'text', 'alt srcset sizes crossOrigin useMap loading:loading decoding fetchPriority referrerPolicy name align');
  reflect(classes.HTMLImageElement, 'flag', 'isMap');
  function sameOriginFrame(frame) {
    var sandbox = getAttr.call(frame, 'sandbox');
    if (sandbox !== null && !/(^|\s)allow-same-origin(\s|$)/i.test(sandbox)) return false;
    var src = getAttr.call(frame, 'src');
    if (getAttr.call(frame, 'srcdoc') !== null || !src || /^\s*about:/i.test(src)) return true;
    try {
      var url = new w.URL(src, document.baseURI);
      return url.protocol !== 'data:' && url.protocol === w.location.protocol && url.host === w.location.host;
    } catch (error) { return false; }
  }
  // What pages take from a fresh frame to have natives nobody has patched.
  // shortcut: there is no second realm, these are the page's own (patches to
  // them show through); give frames a realm when they run scripts.
  var FRAME_GLOBALS = ('Array ArrayBuffer Atomics BigInt BigInt64Array BigUint64Array Boolean DataView Date Error EvalError ' +
    'FinalizationRegistry Float32Array Float64Array Function Int16Array Int32Array Int8Array Intl JSON Map Math Number ' +
    'Object Promise Proxy RangeError ReferenceError Reflect RegExp Set String Symbol SyntaxError TypeError URIError ' +
    'Uint16Array Uint32Array Uint8Array Uint8ClampedArray WeakMap WeakRef WeakSet AggregateError ' +
    'decodeURI decodeURIComponent encodeURI encodeURIComponent escape unescape eval isFinite isNaN parseFloat parseInt ' +
    'Infinity NaN undefined console fetch XMLHttpRequest Headers Request Response URL URLSearchParams TextEncoder TextDecoder ' +
    'AbortController Blob FormData MutationObserver Event CustomEvent EventTarget Node Element HTMLElement ' +
    'setTimeout clearTimeout setInterval clearInterval requestAnimationFrame cancelAnimationFrame queueMicrotask ' +
    'getComputedStyle matchMedia atob btoa structuredClone crypto performance navigator localStorage sessionStorage').split(' ');
  function frameWindow(frame, own) {
    var window = Object.assign(Object.create(EventTarget.prototype), {
      parent: w, top: w, opener: null, closed: false, length: 0,
      postMessage: function () {}, focus: function () {}, blur: function () {}, close: function () {}
    });
    window.window = window.self = window.frames = window;
    if (!own) {
      window.location = { replace: function () {} };
      return window;
    }
    FRAME_GLOBALS.forEach(function (name) { window[name] = w[name]; });
    window.globalThis = window;
    window.document = frame.contentDocument;
    window.frameElement = frame;
    window.location = { href: frame.src || 'about:blank' };
    return window;
  }
  html('HTMLIFrameElement', 'iframe frame', {
    get contentDocument() {
      if (!this.isConnected || !sameOriginFrame(this)) return null;
      return this.$document || (this.$document = newDocument(null, dom.parseDocument('')));
    },
    // shortcut: a frame shows nothing; scripts get an empty document in it.
    get contentWindow() {
      if (!this.isConnected) return null;
      var own = sameOriginFrame(this);
      if (!this.$window || this.$own !== own) {
        this.$own = own;
        this.$window = frameWindow(this, own);
      }
      return this.$window;
    }
  });
  reflect(classes.HTMLIFrameElement, 'url', 'src');
  reflect(classes.HTMLIFrameElement, 'text', 'srcdoc name width height allow loading referrerPolicy');
  reflect(classes.HTMLIFrameElement, 'flag', 'allowFullscreen');
  tokens(classes.HTMLIFrameElement, 'sandbox', 'sandbox');
  html('HTMLLinkElement', 'link', { get sheet() { return /\bstylesheet\b/i.test(this.rel) ? sheetOf(this) : null; } });
  reflect(classes.HTMLLinkElement, 'url', 'href');
  reflect(classes.HTMLLinkElement, 'text', 'rel type media as crossOrigin integrity hreflang sizes fetchPriority referrerPolicy');
  reflect(classes.HTMLLinkElement, 'flag', 'disabled');
  tokens(classes.HTMLLinkElement, 'relList', 'rel');
  html('HTMLStyleElement', 'style', { get sheet() { return sheetOf(this); }, disabled: false });
  reflect(classes.HTMLStyleElement, 'text', 'media type');
  var HTMLScriptElement = html('HTMLScriptElement', 'script', {
    get text() { return this.textContent; }, set text(value) { this.textContent = value; },
    get async() { return this.$async === undefined ? !this.$ran || hasAttr.call(this, 'async') : this.$async; },
    set async(value) { this.$async = !!value; this.toggleAttribute('async', !!value); }
  });
  HTMLScriptElement.supports = function (type) { return type === 'classic' || type === 'module'; };
  reflect(HTMLScriptElement, 'url', 'src');
  reflect(HTMLScriptElement, 'text', 'type charset crossOrigin integrity referrerPolicy fetchPriority event htmlFor:for');
  reflect(HTMLScriptElement, 'flag', 'defer noModule');
  var webgl, evaluate = w.eval;
  // XPath is evaluated only for the pages that use it.
  var paths;
  function xpath() { return paths || (paths = evaluate(dom.gl('xpath'))(w)); }
  class XPathEvaluator {
    evaluate(expression, context, resolver, type) { return xpath().evaluate(expression, context, type); }
    createExpression(expression) { return xpath().compile(expression); }
    createNSResolver(node) { return node; }
  }
  w.XPathEvaluator = XPathEvaluator;
  w.XPathResult = { ANY_TYPE: 0, NUMBER_TYPE: 1, STRING_TYPE: 2, BOOLEAN_TYPE: 3, UNORDERED_NODE_ITERATOR_TYPE: 4,
    ORDERED_NODE_ITERATOR_TYPE: 5, UNORDERED_NODE_SNAPSHOT_TYPE: 6, ORDERED_NODE_SNAPSHOT_TYPE: 7,
    ANY_UNORDERED_NODE_TYPE: 8, FIRST_ORDERED_NODE_TYPE: 9 };
  var HTMLCanvasElement = html('HTMLCanvasElement', 'canvas', {
    getContext: function getContext(kind, attributes) {
      // WebGL is evaluated only for the pages that ask for it.
      if (String(kind) === 'webgl' || String(kind) === 'experimental-webgl') {
        if (this.$context) return null;
        if (!webgl) webgl = evaluate(dom.gl('source'))(w, dom.gl);
        return this.$gl || (this.$gl = webgl(this, attributes));
      }
      if (String(kind) !== '2d' || this.$gl) return null;
      if (!this.$context) this.$context = new CanvasRenderingContext2D(this);
      return this.$context;
    },
    // PNG whatever type is asked for, as the standard allows.
    toDataURL: function toDataURL() {
      var bytes = pngOf(this);
      if (!bytes) return 'data:,';
      var text = '';
      for (var i = 0; i < bytes.length; i += 8192) text += String.fromCharCode.apply(null, bytes.slice(i, i + 8192));
      return 'data:image/png;base64,' + w.btoa(text);
    },
    toBlob: function toBlob(callback) {
      if (typeof callback !== 'function') throw new TypeError('toBlob takes a function.');
      var bytes = pngOf(this);
      later(function () { callback(bytes && new w.Blob([new Uint8Array(bytes)], { type: 'image/png' })); });
    }
  });
  reflect(HTMLCanvasElement, 300, 'width');
  reflect(HTMLCanvasElement, 150, 'height');

  function pngOf(canvas) {
    if (!canvas.$gl) canvas.getContext('2d').$check();
    var bytes = dom.canvas.call(canvas, 'png');
    if (bytes === false) throw new DOMException('The canvas holds cross-origin pixels.', 'SecurityError');
    return bytes;
  }

  // Paths are flattened here, in device pixels; Rust only paints polygons.
  var TAU = Math.PI * 2;
  function mul(m, n) {
    return [m[0] * n[0] + m[2] * n[1], m[1] * n[0] + m[3] * n[1], m[0] * n[2] + m[2] * n[3],
      m[1] * n[2] + m[3] * n[3], m[0] * n[4] + m[2] * n[5] + m[4], m[1] * n[4] + m[3] * n[5] + m[5]];
  }
  function at(m, x, y) { return [m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]]; }
  function inverse(m) {
    var d = m[0] * m[3] - m[1] * m[2];
    if (!d) return null;
    return [m[3] / d, -m[1] / d, -m[2] / d, m[0] / d, (m[2] * m[5] - m[3] * m[4]) / d, (m[1] * m[4] - m[0] * m[5]) / d];
  }
  function finite(list) { for (var i = 0; i < list.length; i++) if (!isFinite(list[i])) return false; return true; }
  function join(subs) {
    return subs.map(function (s) { return s.p.map(function (q) { return q[0] + ' ' + q[1]; }).join(' '); }).join(';');
  }

  class Path2D {
    constructor(from) {
      this.$subs = [];
      this.$m = [1, 0, 0, 1, 0, 0];
      // shortcut: no SVG path strings; parse them here when a page needs it.
      if (from instanceof Path2D) this.addPath(from);
    }
    addPath(other) {
      var subs = this.$subs;
      other.$subs.forEach(function (s) { subs.push({ p: s.p.slice(), c: s.c }); });
    }
    $move(q) { this.$subs.push({ p: [q], c: false }); }
    $line(q) {
      var s = this.$subs[this.$subs.length - 1];
      if (s) s.p.push(q); else this.$move(q);
    }
    $last() { var s = this.$subs[this.$subs.length - 1]; return s && s.p[s.p.length - 1]; }
    $ensure(x, y) { if (!this.$subs.length) this.$move(at(this.$m, x, y)); }
    moveTo(x, y) { if (finite([x, y])) this.$move(at(this.$m, +x, +y)); }
    lineTo(x, y) { if (finite([x, y])) this.$line(at(this.$m, +x, +y)); }
    closePath() {
      var s = this.$subs[this.$subs.length - 1];
      if (s) { s.c = true; this.$move(s.p[0]); }
    }
    bezierCurveTo(a, b, c, d, x, y) {
      if (!finite([a, b, c, d, x, y])) return;
      this.$ensure(a, b);
      var p = this.$last(), q = at(this.$m, a, b), r = at(this.$m, c, d), s = at(this.$m, x, y);
      for (var i = 1; i <= 24; i++) {
        var t = i / 24, u = 1 - t, j = u * u * u, k = 3 * u * u * t, l = 3 * u * t * t, n = t * t * t;
        this.$line([j * p[0] + k * q[0] + l * r[0] + n * s[0], j * p[1] + k * q[1] + l * r[1] + n * s[1]]);
      }
    }
    quadraticCurveTo(a, b, x, y) {
      if (!finite([a, b, x, y])) return;
      this.$ensure(a, b);
      var p = this.$last(), q = at(this.$m, a, b), s = at(this.$m, x, y);
      for (var i = 1; i <= 20; i++) {
        var t = i / 20, u = 1 - t;
        this.$line([u * u * p[0] + 2 * u * t * q[0] + t * t * s[0], u * u * p[1] + 2 * u * t * q[1] + t * t * s[1]]);
      }
    }
    ellipse(x, y, rx, ry, turn, from, to, back) {
      if (!finite([x, y, rx, ry, turn, from, to])) return;
      if (rx < 0 || ry < 0) throw new DOMException('The radius is negative.', 'IndexSizeError');
      var sweep = to - from;
      if (!back && sweep >= TAU || back && sweep <= -TAU) sweep = back ? -TAU : TAU;
      else {
        sweep %= TAU;
        if (!back && sweep < 0) sweep += TAU;
        if (back && sweep > 0) sweep -= TAU;
      }
      var m = this.$m, size = Math.max(rx, ry) * Math.sqrt(Math.abs(m[0] * m[3] - m[1] * m[2]));
      var steps = Math.max(2, Math.min(180, Math.ceil(Math.abs(sweep) * Math.sqrt(size + 1) * 2)));
      var cos = Math.cos(turn), sin = Math.sin(turn);
      for (var i = 0; i <= steps; i++) {
        var t = +from + sweep * i / steps, u = rx * Math.cos(t), v = ry * Math.sin(t);
        this.$line(at(m, +x + u * cos - v * sin, +y + u * sin + v * cos));
      }
    }
    arc(x, y, r, from, to, back) { this.ellipse(x, y, r, r, 0, from, to, back); }
    arcTo(x1, y1, x2, y2, r) {
      if (!finite([x1, y1, x2, y2, r])) return;
      if (r < 0) throw new DOMException('The radius is negative.', 'IndexSizeError');
      this.$ensure(x1, y1);
      var back = inverse(this.$m);
      if (!back) return;
      var p = at(back, this.$last()[0], this.$last()[1]);
      var ax = p[0] - x1, ay = p[1] - y1, bx = x2 - x1, by = y2 - y1;
      var a = Math.hypot(ax, ay), b = Math.hypot(bx, by);
      var cross = ax * by - ay * bx;
      if (!a || !b || !r || Math.abs(cross) < 1e-9) return this.lineTo(x1, y1);
      var half = Math.acos(Math.max(-1, Math.min(1, (ax * bx + ay * by) / a / b))) / 2;
      var d = r / Math.tan(half), h = r / Math.sin(half);
      var mx = ax / a + bx / b, my = ay / a + by / b, n = Math.hypot(mx, my);
      var cx = x1 + mx / n * h, cy = y1 + my / n * h;
      this.arc(cx, cy, r, Math.atan2(y1 + ay / a * d - cy, x1 + ax / a * d - cx),
        Math.atan2(y1 + by / b * d - cy, x1 + bx / b * d - cx), cross > 0);
    }
    rect(x, y, w, h) {
      if (!finite([x, y, w, h])) return;
      x = +x; y = +y;
      var m = this.$m;
      this.$subs.push({ p: [at(m, x, y), at(m, x + +w, y), at(m, x + +w, y + +h), at(m, x, y + +h)], c: true });
      this.$move(at(m, x, y));
    }
    roundRect(x, y, w, h, radii) {
      if (!finite([x, y, w, h])) return;
      var list = radii === undefined ? [0] : [].concat(radii);
      if (!list.length || list.length > 4) throw new RangeError('roundRect takes one to four radii.');
      var r = list.map(function (v) { return typeof v === 'object' && v ? +v.x : +v; });
      if (r.some(function (v) { return v < 0; })) throw new RangeError('A radius is negative.');
      x = +x; y = +y; w = +w; h = +h;
      if (w < 0) { x += w; w = -w; }
      if (h < 0) { y += h; h = -h; }
      var c = [r[0], r.length > 1 ? r[1] : r[0], r.length > 2 ? r[2] : r[0], r.length > 3 ? r[3] : r.length > 1 ? r[1] : r[0]];
      var k = Math.min(1, w / (c[0] + c[1] || 1), w / (c[2] + c[3] || 1), h / (c[0] + c[3] || 1), h / (c[1] + c[2] || 1));
      c = c.map(function (v) { return v * k; });
      var q = Math.PI / 2;
      this.$move(at(this.$m, x + c[0], y));
      this.arc(x + w - c[1], y + c[1], c[1], -q, 0);
      this.arc(x + w - c[2], y + h - c[2], c[2], 0, q);
      this.arc(x + c[3], y + h - c[3], c[3], q, 2 * q);
      this.arc(x + c[0], y + c[0], c[0], 2 * q, 3 * q);
      this.closePath();
    }
  }

  // Stroke pieces are convex and all wound the same way, so they add up.
  function piece(out, pts) {
    var area = 0;
    for (var i = 0; i < pts.length; i++) {
      var a = pts[i], b = pts[(i + 1) % pts.length];
      area += a[0] * b[1] - b[0] * a[1];
    }
    if (area < 0) pts.reverse();
    out.push({ p: pts });
  }
  function disc(out, q, r) {
    var pts = [];
    for (var i = 0; i < 16; i++) pts.push([q[0] + r * Math.cos(i * TAU / 16), q[1] + r * Math.sin(i * TAU / 16)]);
    piece(out, pts);
  }
  // The pieces of each line that a dash pattern paints.
  function dashed(subs, dash, offset, scale) {
    var sizes = dash.map(function (n) { return n * scale; });
    var total = sizes.reduce(function (a, b) { return a + b; }, 0), out = [];
    if (!(total > 0)) return subs;
    subs.forEach(function (s) {
      var p = s.c && s.p.length > 1 ? s.p.concat([s.p[0]]) : s.p;
      var left = (offset * scale % total + total) % total, i = 0;
      while (left >= sizes[i]) { left -= sizes[i]; i = (i + 1) % sizes.length; }
      var rest = sizes[i] - left, on = i % 2 === 0, piece = on && p.length ? [p[0]] : null;
      for (var k = 0; k + 1 < p.length; k++) {
        var a = p[k], b = p[k + 1], length = Math.hypot(b[0] - a[0], b[1] - a[1]), at = 0;
        while (length - at > rest && out.length < 20000) {
          at += rest;
          var q = [a[0] + (b[0] - a[0]) * at / length, a[1] + (b[1] - a[1]) * at / length];
          if (on) { piece.push(q); out.push({ p: piece, c: false }); piece = null; } else piece = [q];
          on = !on;
          i = (i + 1) % sizes.length;
          rest = sizes[i];
        }
        rest -= length - at;
        if (on) piece.push(b);
      }
      if (on && piece && piece.length > 1) out.push({ p: piece, c: false });
    });
    return out;
  }
  function outline(subs, width, cap, joint, limit) {
    var out = [], half = width / 2;
    subs.forEach(function (s) {
      var p = s.p.filter(function (q, i) { return !i || q[0] !== s.p[i - 1][0] || q[1] !== s.p[i - 1][1]; });
      if (s.c && p.length > 1) p.push(p[0]);
      if (p.length < 2) return;
      var d = [];
      for (var i = 0; i + 1 < p.length; i++) {
        var dx = p[i + 1][0] - p[i][0], dy = p[i + 1][1] - p[i][1], l = Math.hypot(dx, dy) || 1;
        d.push([dx / l, dy / l]);
      }
      d.forEach(function (u, i) {
        var a = p[i], b = p[i + 1], nx = -u[1] * half, ny = u[0] * half;
        if (!s.c && cap === 'square') {
          if (i === 0) a = [a[0] - u[0] * half, a[1] - u[1] * half];
          if (i === d.length - 1) b = [b[0] + u[0] * half, b[1] + u[1] * half];
        }
        piece(out, [[a[0] + nx, a[1] + ny], [b[0] + nx, b[1] + ny], [b[0] - nx, b[1] - ny], [a[0] - nx, a[1] - ny]]);
      });
      if (!s.c && cap === 'round') { disc(out, p[0], half); disc(out, p[p.length - 1], half); }
      for (var j = s.c ? 0 : 1; j < d.length; j++) {
        var v = d[j], w = d[(j + d.length - 1) % d.length], q = p[j];
        var cross = w[0] * v[1] - w[1] * v[0];
        if (joint === 'round') { disc(out, q, half); continue; }
        if (!cross) continue;
        var side = cross > 0 ? -half : half;
        var e = [q[0] - w[1] * side, q[1] + w[0] * side], f = [q[0] - v[1] * side, q[1] + v[0] * side];
        var t = ((f[0] - e[0]) * v[1] - (f[1] - e[1]) * v[0]) / cross;
        var tip = [e[0] + w[0] * t, e[1] + w[1] * t];
        if (joint === 'miter' && Math.hypot(tip[0] - q[0], tip[1] - q[1]) <= limit * half) piece(out, [q, e, tip, f]);
        else piece(out, [q, e, f]);
      }
    });
    return out;
  }

  function color(text) { return dom.canvas.call(null, 'color', text); }
  class CanvasGradient {
    constructor(radial, at) { this.$radial = radial; this.$at = at; this.$stops = []; }
    addColorStop(offset, text) {
      offset = +offset;
      if (!(offset >= 0 && offset <= 1)) throw new DOMException('The offset is out of range.', 'IndexSizeError');
      var c = color(String(text));
      if (!c) throw new DOMException('Not a colour.', 'SyntaxError');
      this.$stops.push([offset].concat(c));
      this.$stops.sort(function (a, b) { return a[0] - b[0]; });
    }
  }

  class CanvasPattern {
    constructor(image, x, y) { this.$image = image; this.$x = x; this.$y = y; this.$m = [1, 0, 0, 1, 0, 0]; }
    setTransform(o) {
      o = o || {};
      var m = [o.a === undefined ? 1 : +o.a, +o.b || 0, +o.c || 0, o.d === undefined ? 1 : +o.d, +o.e || 0, +o.f || 0];
      if (finite(m)) this.$m = m;
    }
  }
  var COMPOSITES = ('source-over source-in source-out source-atop destination-over destination-in destination-out ' +
    'destination-atop lighter copy xor multiply screen overlay darken lighten difference').split(' ');
  function winds(subs, x, y, even) {
    var turns = 0;
    subs.forEach(function (s) {
      for (var i = 0; i < s.p.length; i++) {
        var a = s.p[i], b = s.p[(i + 1) % s.p.length];
        if ((a[1] <= y) === (b[1] <= y)) continue;
        if (x < a[0] + (y - a[1]) / (b[1] - a[1]) * (b[0] - a[0])) turns += b[1] > a[1] ? 1 : -1;
      }
    });
    return even ? !!(turns & 1) : turns !== 0;
  }

  var START = {
    fill: '#000000', stroke: '#000000', lineWidth: 1, lineCap: 'butt', lineJoin: 'miter', miterLimit: 10,
    globalAlpha: 1, font: '10px sans-serif', textAlign: 'start', textBaseline: 'alphabetic',
    globalCompositeOperation: 'source-over', filter: 'none', shadowColor: 'rgba(0, 0, 0, 0)', shadowBlur: 0,
    shadowOffsetX: 0, shadowOffsetY: 0, dash: [], lineDashOffset: 0, direction: 'ltr', letterSpacing: '0px',
    wordSpacing: '0px', fontKerning: 'auto', imageSmoothingEnabled: true, imageSmoothingQuality: 'low', m: [1, 0, 0, 1, 0, 0], clips: ''
  };
  class CanvasRenderingContext2D {
    constructor(canvas) { this.canvas = canvas; this.$size(); }
    $size() {
      this.$key = this.canvas.width + 'x' + this.canvas.height;
      this.$s = Object.assign({}, START);
      this.$stack = [];
      this.$path = new Path2D();
      dom.canvas.call(this.canvas, 'open', this.canvas.width, this.canvas.height);
    }
    // A new size empties the canvas and its state.
    $check() { if (this.$key !== this.canvas.width + 'x' + this.canvas.height) this.$size(); }
    save() { this.$check(); if (this.$stack.length < 512) this.$stack.push(Object.assign({}, this.$s)); }
    restore() { this.$check(); if (this.$stack.length) { this.$s = this.$stack.pop(); this.$path.$m = this.$s.m; } }
    reset() { this.$size(); }
    $matrix(m) { this.$check(); if (finite(m)) this.$s.m = this.$path.$m = m; }
    transform(a, b, c, d, e, f) { this.$matrix(mul(this.$s.m, [+a, +b, +c, +d, +e, +f])); }
    setTransform(a, b, c, d, e, f) {
      if (a === undefined || typeof a === 'object') {
        var o = a || {};
        a = o.a === undefined ? 1 : o.a; b = o.b || 0; c = o.c || 0; d = o.d === undefined ? 1 : o.d; e = o.e || 0; f = o.f || 0;
      }
      this.$matrix([+a, +b, +c, +d, +e, +f]);
    }
    resetTransform() { this.$matrix([1, 0, 0, 1, 0, 0]); }
    getTransform() {
      var m = this.$s.m;
      return { a: m[0], b: m[1], c: m[2], d: m[3], e: m[4], f: m[5] };
    }
    translate(x, y) { this.transform(1, 0, 0, 1, x, y); }
    scale(x, y) { this.transform(x, 0, 0, y, 0, 0); }
    rotate(a) { this.transform(Math.cos(a), Math.sin(a), -Math.sin(a), Math.cos(a), 0, 0); }
    beginPath() { this.$check(); this.$path = new Path2D(); this.$path.$m = this.$s.m; }
    $paint(style) {
      if (style instanceof CanvasPattern) {
        var undo = inverse(mul(this.$s.m, style.$m)), image = style.$image;
        var shown = image instanceof HTMLCanvasElement ? [1, 1, 1, 1] : dom.canvas.call(image, 'source');
        if (!undo || !shown) return null;
        return { source: image, text: [3].concat(undo, style.$x, style.$y, shown[2] / shown[0], shown[3] / shown[1]).join(' ') };
      }
      if (style instanceof CanvasGradient) {
        var back = inverse(this.$s.m);
        if (!back || !style.$stops.length) return null;
        return [1].concat(back, style.$radial, style.$at, [].concat.apply([], style.$stops)).join(' ');
      }
      return [0].concat(color(style)).join(' ');
    }
    $fill(subs, paint, rule, erase, source, alpha) {
      if (paint === null) return;
      if (typeof paint === 'object') { source = paint.source; paint = paint.text; }
      var s = this.$s, effects = s.filter === 'none' ? '' : s.filter, c = color(s.shadowColor);
      if (c && c[3] && (s.shadowBlur || s.shadowOffsetX || s.shadowOffsetY)) {
        effects += ' drop-shadow(' + Math.round(s.shadowOffsetX) + 'px ' + Math.round(s.shadowOffsetY) + 'px ' +
          Math.round(s.shadowBlur / 2) + 'px rgba(' + c[0] + ', ' + c[1] + ', ' + c[2] + ', ' + c[3] / 255 + '))';
      }
      dom.canvas.call(this.canvas, 'fill', join(subs), paint, alpha === undefined ? s.globalAlpha : alpha,
        rule || 'nonzero', erase || '', s.clips, source, s.globalCompositeOperation, effects.trim());
    }
    // A Path2D is in the canvas's space; the current path is already placed.
    $subs(path) {
      if (!(path instanceof Path2D)) return this.$path.$subs;
      var m = this.$s.m;
      return path.$subs.map(function (s) { return { p: s.p.map(function (q) { return at(m, q[0], q[1]); }), c: s.c }; });
    }
    fill(path, rule) {
      this.$check();
      if (typeof path === 'string') rule = path;
      this.$fill(this.$subs(path), this.$paint(this.$s.fill), rule);
    }
    clip(path, rule) {
      this.$check();
      if (typeof path === 'string') rule = path;
      if (this.$s.clips.length < 1e6) this.$s.clips += (rule === 'evenodd' ? 'e' : 'n') + join(this.$subs(path)) + '\n';
    }
    $stroke(subs) {
      var s = this.$s, m = s.m;
      // shortcut: the pen stays round under uneven scaling and skew.
      var width = s.lineWidth * Math.sqrt(Math.abs(m[0] * m[3] - m[1] * m[2]));
      if (s.dash.length) subs = dashed(subs, s.dash, s.lineDashOffset, width / s.lineWidth);
      this.$fill(outline(subs, width, s.lineCap, s.lineJoin, s.miterLimit), this.$paint(s.stroke));
    }
    stroke(path) { this.$check(); this.$stroke(this.$subs(path)); }
    $rect(x, y, w, h) {
      this.$check();
      var path = new Path2D();
      path.$m = this.$s.m;
      path.rect(x, y, w, h);
      return path.$subs;
    }
    fillRect(x, y, w, h) { var r = this.$rect(x, y, w, h); this.$fill(r, this.$paint(this.$s.fill)); }
    strokeRect(x, y, w, h) { this.$stroke(this.$rect(x, y, w, h).slice(0, 1)); }
    clearRect(x, y, w, h) { this.$fill(this.$rect(x, y, w, h), '0', 'nonzero', 'erase'); }
    createLinearGradient(x0, y0, x1, y1) {
      if (!finite([x0, y0, x1, y1])) throw new TypeError('The gradient line is not finite.');
      return new CanvasGradient(0, [+x0, +y0, 0, +x1, +y1, 0]);
    }
    createConicGradient(start, x, y) {
      if (!finite([start, x, y])) throw new TypeError('The conic gradient is not finite.');
      return new CanvasGradient(2, [+x, +y, +start, 0, 0, 0]);
    }
    createPattern(image, repetition) {
      if (image && image.$canvas) image = image.$canvas;
      var how = { '': [1, 1], repeat: [1, 1], 'repeat-x': [1, 0], 'repeat-y': [0, 1], 'no-repeat': [0, 0] }[repetition || ''];
      if (!how) throw new DOMException('Not a repetition.', 'SyntaxError');
      if (!(image instanceof HTMLCanvasElement || image instanceof HTMLImageElement)) throw new TypeError('createPattern takes an image or a canvas.');
      return new CanvasPattern(image, how[0], how[1]);
    }
    isPointInPath(path, x, y, rule) {
      this.$check();
      if (!(path instanceof Path2D)) { rule = y; y = x; x = path; path = null; }
      return finite([x, y]) && winds(this.$subs(path), +x, +y, rule === 'evenodd');
    }
    isPointInStroke(path, x, y) {
      this.$check();
      if (!(path instanceof Path2D)) { y = x; x = path; path = null; }
      var s = this.$s, m = s.m, width = s.lineWidth * Math.sqrt(Math.abs(m[0] * m[3] - m[1] * m[2]));
      return finite([x, y]) && winds(outline(this.$subs(path), width, s.lineCap, s.lineJoin, s.miterLimit), +x, +y);
    }
    createRadialGradient(x0, y0, r0, x1, y1, r1) {
      if (!finite([x0, y0, r0, x1, y1, r1])) throw new TypeError('The gradient circles are not finite.');
      if (r0 < 0 || r1 < 0) throw new DOMException('The radius is negative.', 'IndexSizeError');
      return new CanvasGradient(1, [+x0, +y0, +r0, +x1, +y1, +r1]);
    }
    // Text uses the browser's own strokes, whatever family the font names.
    $font() {
      var size = /([0-9.]+)px/.exec(this.$s.font);
      return { px: size ? +size[1] : 10, bold: /\b(bold|bolder|[6-9]00)\b/.test(this.$s.font) };
    }
    $glyphs(text) {
      var x = 0, em = this.$font().px;
      var extra = function (length) { return (parseFloat(length) || 0) * (/em$/.test(length) ? 1 : 1 / em) * 1000; };
      var list = Array.from(String(text).replace(/\s/g, ' ')).slice(0, 2000).map(function (c) {
        var g = dom.canvas.call(null, 'strokes', c);
        var out = { x: x, g: g };
        x += (g[0] || 0) / 1000 + extra(this.$s.letterSpacing) + (c === ' ' ? extra(this.$s.wordSpacing) : 0);
        return out;
      }, this);
      return { list: list, width: x };
    }
    measureText(text) {
      var px = this.$font().px, width = this.$glyphs(text).width * px / 1000;
      return { width: width, actualBoundingBoxLeft: 0, actualBoundingBoxRight: width, actualBoundingBoxAscent: px * 0.72,
        actualBoundingBoxDescent: px * 0.22, fontBoundingBoxAscent: px * 0.93, fontBoundingBoxDescent: px * 0.27 };
    }
    fillText(text, x, y, max) { this.$text(text, x, y, max, this.$s.fill, 0); }
    strokeText(text, x, y, max) { this.$text(text, x, y, max, this.$s.stroke, 1); }
    // shortcut: strokeText draws the glyph's line in the stroke style, not its outline.
    $text(text, x, y, max, style, thin) {
      this.$check();
      if (!finite([x, y]) || max !== undefined && !(max > 0)) return;
      var s = this.$s, f = this.$font(), run = this.$glyphs(text), unit = f.px / 1000;
      var width = run.width * unit, squeeze = max !== undefined && width > max ? max / width : 1;
      var shift = { center: 0.5, right: 1, end: 1 }[s.textAlign] || 0;
      var drop = { top: 0.93, hanging: 0.72, middle: 0.33, bottom: -0.27, ideographic: -0.27 }[s.textBaseline] || 0;
      var left = x - width * squeeze * shift, base = +y + drop * f.px;
      var pen = thin ? s.lineWidth / f.px : f.bold ? 0.13 : 0.085;
      var subs = [];
      // shortcut: glyph units are taken as thousandths of the size, y down from the baseline.
      run.list.forEach(function (c) {
        for (var i = 1; i + 3 < c.g.length; i += 4) {
          var a = at(s.m, left + (c.x + c.g[i] / 1000) * unit * squeeze, base - c.g[i + 1] / 1000 * unit);
          var b = at(s.m, left + (c.x + c.g[i + 2] / 1000) * unit * squeeze, base - c.g[i + 3] / 1000 * unit);
          subs.push({ p: [a, b], c: false });
        }
      });
      var m = s.m, size = pen * f.px * Math.sqrt(Math.abs(m[0] * m[3] - m[1] * m[2]));
      this.$fill(outline(subs, size, 'round', 'round', 10), this.$paint(style));
    }
    drawImage(image, a, b, c, d, e, f, g, h) {
      this.$check();
      // An OffscreenCanvas and an ImageBitmap hold their pixels in a canvas.
      if (image && image.$canvas) image = image.$canvas;
      var nw, nh, kx = 1, ky = 1;
      if (image instanceof HTMLCanvasElement) { nw = image.width; nh = image.height; }
      else if (image instanceof HTMLImageElement) {
        var info = !image.$loading && dom.canvas.call(image, 'source');
        if (!info) return;
        nw = info[0]; nh = info[1]; kx = info[2] / nw; ky = info[3] / nh;
      } else if (image instanceof classes.HTMLVideoElement) {
        var shown = image.videoWidth && dom.canvas.call(image, 'source');
        if (!shown) return;
        nw = image.videoWidth; nh = image.videoHeight; kx = shown[2] / nw; ky = shown[3] / nh;
      } else throw new TypeError('drawImage takes an image or a canvas.');
      var sx = 0, sy = 0, sw = nw, sh = nh, dx = a, dy = b, dw = sw, dh = sh;
      if (arguments.length >= 9) { sx = +a; sy = +b; sw = +c; sh = +d; dx = e; dy = f; dw = g; dh = h; }
      else if (arguments.length >= 5) { dw = c; dh = d; }
      if (!finite([sx, sy, sw, sh, dx, dy, dw, dh]) || !sw || !sh || !dw || !dh) return;
      var back = inverse(mul(this.$s.m, [dw / sw, 0, 0, dh / sh, dx - sx * dw / sw, dy - sy * dh / sh]));
      if (!back) return;
      var paint = [2].concat(mul([kx, 0, 0, ky, 0, 0], back), Math.min(sx, sx + sw) * kx, Math.min(sy, sy + sh) * ky,
        Math.abs(sw) * kx, Math.abs(sh) * ky).join(' ');
      this.$fill(this.$rect(dx, dy, dw, dh), paint, 'nonzero', '', image);
    }
    createImageData(w, h) {
      if (typeof w === 'object') { h = w.height; w = w.width; }
      w = Math.floor(Math.abs(w)); h = Math.floor(Math.abs(h));
      if (!w || !h) throw new DOMException('The size is zero.', 'IndexSizeError');
      if (w * h > 4194304) throw new RangeError('The picture is too large.');
      return { width: w, height: h, data: new Uint8ClampedArray(w * h * 4), colorSpace: 'srgb' };
    }
    getImageData(x, y, w, h) {
      this.$check();
      if (w < 0) { x = +x + +w; w = -w; }
      if (h < 0) { y = +y + +h; h = -h; }
      var out = this.createImageData(w, h);
      var bytes = dom.canvas.call(this.canvas, 'get', [x, y, out.width, out.height].join(' '));
      if (bytes === false) throw new DOMException('The canvas holds cross-origin pixels.', 'SecurityError');
      if (bytes) out.data.set(bytes);
      return out;
    }
    putImageData(image, x, y) {
      this.$check();
      dom.canvas.call(this.canvas, 'put', [x, y, image.width, image.height].join(' '), Array.prototype.join.call(image.data, ' '));
    }
    setLineDash(list) {
      this.$check();
      var sizes = Array.from(list, Number);
      if (!sizes.every(function (n) { return isFinite(n) && n >= 0; })) return;
      this.$s.dash = sizes.length % 2 ? sizes.concat(sizes) : sizes;
    }
    getLineDash() { this.$check(); return this.$s.dash.slice(); }
    getContextAttributes() { return { alpha: true, colorSpace: 'srgb', desynchronized: false, willReadFrequently: false }; }
    isContextLost() { return false; }
  }
  ['fillStyle:fill', 'strokeStyle:stroke'].forEach(function (pair) {
    var name = pair.split(':')[0], key = pair.split(':')[1];
    Object.defineProperty(CanvasRenderingContext2D.prototype, name, {
      get: function () { return this.$s[key]; },
      set: function (v) { if (v instanceof CanvasGradient || v instanceof CanvasPattern || typeof v === 'string' && color(v)) this.$s[key] = v; }
    });
  });
  ['lineWidth', 'miterLimit', 'globalAlpha', 'lineCap', 'lineJoin', 'font', 'textAlign', 'textBaseline',
    'globalCompositeOperation', 'lineDashOffset', 'direction', 'letterSpacing', 'wordSpacing', 'fontKerning',
    'imageSmoothingEnabled', 'imageSmoothingQuality', 'filter', 'shadowColor', 'shadowBlur', 'shadowOffsetX', 'shadowOffsetY'].forEach(function (name) {
    Object.defineProperty(CanvasRenderingContext2D.prototype, name, {
      get: function () { return this.$s[name]; },
      set: function (v) {
        var old = START[name];
        if (typeof old === 'number') {
          v = +v;
          var fits = name === 'globalAlpha' ? v >= 0 && v <= 1 : name === 'shadowBlur' ? v >= 0 :
            name.indexOf('shadowOffset') === 0 || name === 'lineDashOffset' || v > 0;
          if (!(isFinite(v) && fits)) return;
        } else if (typeof old === 'boolean') v = !!v;
        else if (name === 'globalCompositeOperation' && COMPOSITES.indexOf(v) < 0 ||
          name === 'shadowColor' && !color(String(v))) return;
        this.$s[name] = v;
      }
    });
  });
  ['moveTo', 'lineTo', 'closePath', 'bezierCurveTo', 'quadraticCurveTo', 'arc', 'arcTo', 'ellipse', 'rect', 'roundRect'].forEach(function (name) {
    CanvasRenderingContext2D.prototype[name] = function () {
      this.$check();
      this.$path.$m = this.$s.m;
      this.$path[name].apply(this.$path, arguments);
    };
  });
  w.Path2D = Path2D;
  w.CanvasGradient = CanvasGradient;
  w.CanvasPattern = CanvasPattern;

  // A canvas nobody sees stands behind an OffscreenCanvas and an ImageBitmap.
  function unseen(width, height) {
    var el = w.document.createElement('canvas');
    el.width = width; el.height = height;
    return el;
  }
  class OffscreenCanvas extends w.EventTarget {
    constructor(width, height) { super(); this.$canvas = unseen(width, height); }
    get width() { return this.$canvas.width; }
    set width(v) { this.$canvas.width = v; }
    get height() { return this.$canvas.height; }
    set height(v) { this.$canvas.height = v; }
    // shortcut: `context.canvas` is the element behind.
    getContext(kind, attributes) { return this.$canvas.getContext(kind, attributes); }
    convertToBlob() {
      var el = this.$canvas;
      return new Promise(function (resolve, reject) {
        el.toBlob(function (blob) { if (blob) resolve(blob); else reject(new DOMException('No picture.', 'EncodingError')); });
      });
    }
    transferToImageBitmap() {
      var taken = new ImageBitmap(this.$canvas);
      this.$canvas = unseen(this.width, this.height);
      return taken;
    }
  }
  class ImageBitmap {
    constructor(canvas) { if (!(canvas instanceof HTMLCanvasElement)) throw new TypeError('Illegal constructor'); this.$canvas = canvas; }
    get width() { return this.$canvas ? this.$canvas.width : 0; }
    get height() { return this.$canvas ? this.$canvas.height : 0; }
    close() { if (this.$canvas) this.$canvas.width = 0; this.$canvas = null; }
  }
  function createImageBitmap(source, sx, sy, sw, sh, options) {
    var args = arguments;
    function bitmap(from) {
      var crop = typeof sx === 'number', o = (crop ? options : sx) || {};
      var width = crop ? Math.abs(sw) : from.naturalWidth || from.videoWidth || from.width;
      var height = crop ? Math.abs(sh) : from.naturalHeight || from.videoHeight || from.height;
      if (!width || !height) throw new DOMException('The source has no size.', 'InvalidStateError');
      var out = unseen(o.resizeWidth || width, o.resizeHeight || height), pen = out.getContext('2d');
      var whole = from.data && !from.tagName;
      if (whole) { from = unseen(from.width, from.height); from.getContext('2d').putImageData(source, 0, 0); }
      if (crop) pen.drawImage(from, sx, sy, sw, sh, 0, 0, out.width, out.height);
      else pen.drawImage(from, 0, 0, out.width, out.height);
      return new ImageBitmap(out);
    }
    return new Promise(function (resolve, reject) {
      if (args.length === 0 || !source) throw new TypeError('createImageBitmap takes a picture.');
      if (!(source instanceof w.Blob)) return resolve(bitmap(source.$canvas || source));
      var image = w.document.createElement('img'), url = w.URL.createObjectURL(source);
      image.onload = function () { w.URL.revokeObjectURL(url); try { resolve(bitmap(image)); } catch (e) { reject(e); } };
      image.onerror = function () { w.URL.revokeObjectURL(url); reject(new DOMException('Not a picture.', 'InvalidStateError')); };
      image.src = url;
    });
  }
  w.OffscreenCanvas = OffscreenCanvas;
  w.ImageBitmap = ImageBitmap;
  w.createImageBitmap = createImageBitmap;
  w.CanvasRenderingContext2D = CanvasRenderingContext2D;
  var HTMLMediaElement = html('HTMLMediaElement', '', {
    get textTracks() { return Array.prototype.map.call(this.querySelectorAll('track'), function (each) { return each.track; }); },
    addTextTrack: function addTextTrack(kind, label, language) { return new TextTrack(kind, label || '', language || ''); },
    setMediaKeys: function setMediaKeys(keys) { this.$keys = keys; return Promise.resolve(); },
    get mediaKeys() { return this.$keys || null; }
  });
  reflect(HTMLMediaElement, 'url', 'src');
  reflect(HTMLMediaElement, 'text', 'preload crossOrigin');
  reflect(HTMLMediaElement, 'flag', 'autoplay loop controls muted defaultMuted:muted');
  html('HTMLAudioElement', 'audio', null, HTMLMediaElement);
  html('HTMLVideoElement', 'video', null, HTMLMediaElement);
  reflect(classes.HTMLVideoElement, 'url', 'poster');
  reflect(classes.HTMLVideoElement, 0, 'width height');
  reflect(classes.HTMLVideoElement, 'flag', 'playsInline');
  w.$iron_media(HTMLMediaElement, classes.HTMLVideoElement);
  w.$iron_media = undefined;
  // `new Image()`, `new Audio()` and `new Option()`.
  function maker(name, Class, build) {
    var f = function () { if (!new.target) throw new TypeError('use `new`'); return build.apply(null, arguments); };
    Object.defineProperty(f, 'name', { value: name });
    f.prototype = Class.prototype;
    publish(name, f);
  }
  maker('Image', classes.HTMLImageElement, function (width, height) {
    var image = dom.create('img');
    if (width !== undefined) image.width = width;
    if (height !== undefined) image.height = height;
    return image;
  });
  maker('Audio', classes.HTMLAudioElement, function (src) {
    var audio = dom.create('audio');
    if (src !== undefined) audio.src = src;
    return audio;
  });
  maker('Option', { prototype: null }, function (text, value, _, selected) {
    var option = dom.create('option');
    if (text !== undefined) option.textContent = text;
    if (value !== undefined) option.value = value;
    if (selected) option.selected = true;
    return option;
  });

  // ---- forms ----
  function closestForm(element) {
    var id = getAttr.call(element, 'form');
    return id ? document.getElementById(id) : element.closest('form');
  }
  function validityOf(problem) {
    var state = { valid: !problem };
    ['valueMissing', 'typeMismatch', 'patternMismatch', 'tooLong', 'tooShort', 'rangeUnderflow', 'rangeOverflow',
      'stepMismatch', 'badInput', 'customError'].forEach(function (name) { state[name] = name === problem; });
    return state;
  }
  function problemOf(field) {
    if (field.$problem) return 'customError';
    if (field.disabled || field.type === 'hidden' || field.type === 'submit' || field.type === 'button') return '';
    var value = field.value, type = field.type;
    if (field.required) {
      if (type === 'checkbox' && !field.checked) return 'valueMissing';
      if (type === 'radio') {
        if (!group(field).some(function (other) { return other.checked; })) return 'valueMissing';
      } else if (!value) return 'valueMissing';
    }
    if (!value) return '';
    if (type === 'email' && !/^[^\s@]+@[^\s@]+$/.test(value)) return 'typeMismatch';
    if (type === 'url' && !URL.canParse(value)) return 'typeMismatch';
    var pattern = getAttr.call(field, 'pattern');
    if (pattern) try { if (!new RegExp('^(?:' + pattern + ')$', 'u').test(value)) return 'patternMismatch'; } catch (error) { /* ignored, as the standard says */ }
    if (type === 'number' || type === 'range') {
      if (hasAttr.call(field, 'min') && Number(value) < Number(field.min)) return 'rangeUnderflow';
      if (hasAttr.call(field, 'max') && Number(value) > Number(field.max)) return 'rangeOverflow';
    }
    return '';
  }
  // What every control has.
  var control = {
    get form() { return closestForm(this); },
    get labels() {
      var self = this;
      return fixed(dom.byTag.call(document, 'label').filter(function (label) { return label.control === self; }));
    },
    get willValidate() { return !this.disabled; },
    get validity() { return validityOf(problemOf(this)); },
    get validationMessage() { return this.$problem || (problemOf(this) ? 'Please check this field.' : ''); },
    setCustomValidity: function setCustomValidity(message) { this.$problem = String(message); },
    checkValidity: function checkValidity() {
      if (!problemOf(this)) return true;
      dispatch(this, new Event('invalid', { cancelable: true }));
      return false;
    },
    reportValidity: function reportValidity() { return this.checkValidity(); }
  };
  var textual = {
    select: function select() { this.setSelectionRange(0, this.value.length); },
    setSelectionRange: function setSelectionRange(start, end, direction) {
      var length = this.value.length;
      end = Math.min(Number(end) || 0, length);
      this.$selection = [Math.min(Number(start) || 0, end), end, direction || 'none'];
    },
    get selectionStart() { return this.$selection ? Math.min(this.$selection[0], this.value.length) : this.value.length; },
    set selectionStart(at) { this.setSelectionRange(at, Math.max(at, this.selectionEnd)); },
    get selectionEnd() { return this.$selection ? Math.min(this.$selection[1], this.value.length) : this.value.length; },
    set selectionEnd(at) { this.setSelectionRange(Math.min(this.selectionStart, at), at); },
    get selectionDirection() { return this.$selection ? this.$selection[2] : 'none'; },
    setRangeText: function setRangeText(text, start, end) {
      var value = this.value;
      if (start === undefined) { start = this.selectionStart; end = this.selectionEnd; }
      this.value = value.slice(0, start) + text + value.slice(end);
    }
  };
  function group(radio) {
    var root = radio.form || dom.root.call(radio), name = radio.name;
    if (!name) return [radio];
    return dom.byAttribute.call(root, 'name', name).filter(function (other) {
      return other.type === 'radio' && other.form === radio.form;
    });
  }
  var INPUT_TYPES = ('hidden text search tel url email password date month week time datetime-local number range ' +
    'color checkbox radio file submit image reset button').split(' ');
  // The live value of a control is its attribute: that is what is drawn and
  // sent. The value it started with is kept apart.
  function setValue(field, value) {
    if (field.$default === undefined) field.$default = getAttr.call(field, 'value');
    changeAttr(field, 'value', value === null ? '' : String(value));
  }
  function setFlag(field, name, on) {
    var slot = '$default' + name;
    if (field[slot] === undefined) field[slot] = hasAttr.call(field, name);
    if (on) changeAttr(field, name, ''); else if (hasAttr.call(field, name)) changeAttr(field, name, null);
  }
  var HTMLInputElement = html('HTMLInputElement', 'input', {
    get type() { var type = lower(getAttr.call(this, 'type') || 'text'); return INPUT_TYPES.indexOf(type) < 0 ? 'text' : type; },
    set type(value) { setAttr(this, 'type', value); },
    get value() {
      var value = getAttr.call(this, 'value');
      if (value !== null) return this.type === 'file' ? '' : value;
      return this.type === 'checkbox' || this.type === 'radio' ? 'on' : '';
    },
    set value(value) { setValue(this, value); },
    get defaultValue() { return (this.$default === undefined ? getAttr.call(this, 'value') : this.$default) || ''; },
    set defaultValue(value) { if (this.$default === undefined) setAttr(this, 'value', value); else this.$default = String(value); },
    get checked() { return hasAttr.call(this, 'checked'); },
    set checked(on) {
      if (on && this.type === 'radio') {
        group(this).forEach(function (other) { if (other !== this && other.checked) setFlag(other, 'checked', false); }, this);
      }
      setFlag(this, 'checked', !!on);
    },
    get defaultChecked() { return this.$defaultchecked === undefined ? this.checked : this.$defaultchecked; },
    set defaultChecked(on) { if (this.$defaultchecked === undefined) this.checked = on; else this.$defaultchecked = !!on; },
    get valueAsNumber() { return this.value === '' ? NaN : this.type === 'date' ? Date.parse(this.value) : Number(this.value); },
    set valueAsNumber(value) { this.value = isNaN(value) ? '' : value; },
    get valueAsDate() { var time = Date.parse(this.value); return isNaN(time) ? null : new Date(time); },
    set valueAsDate(date) { this.value = date ? date.toISOString().slice(0, 10) : ''; },
    get files() { return this.type === 'file' ? this.$files || (this.$files = fixed([], FileList)) : null; },
    set files(files) { this.$files = files; },
    get list() { var id = getAttr.call(this, 'list'); return id ? document.getElementById(id) : null; },
    stepUp: function stepUp(n) { step(this, n === undefined ? 1 : n); },
    stepDown: function stepDown(n) { step(this, -(n === undefined ? 1 : n)); },
    showPicker: function showPicker() {}
  });
  function step(field, n) {
    var value = (Number(field.value) || 0) + n * (Number(getAttr.call(field, 'step')) || 1);
    if (hasAttr.call(field, 'min')) value = Math.max(value, Number(field.min));
    if (hasAttr.call(field, 'max')) value = Math.min(value, Number(field.max));
    field.value = value;
  }
  class FileList { constructor() { illegal(); } item(i) { return this[i] || null; } }
  hidden(FileList.prototype, Symbol.iterator, list[Symbol.iterator]);
  mix(HTMLInputElement, control);
  mix(HTMLInputElement, textual);
  reflect(HTMLInputElement, 'text', 'name placeholder pattern min max step accept alt autocomplete dirName ' +
    'formEnctype formMethod formTarget');
  reflect(HTMLInputElement, 'url', 'src formAction');
  reflect(HTMLInputElement, 'flag', 'disabled required readOnly multiple formNoValidate');
  reflect(HTMLInputElement, -1, 'maxLength minLength');
  reflect(HTMLInputElement, 20, 'size');
  reflect(HTMLInputElement, 0, 'width height');
  hidden(HTMLInputElement.prototype, 'indeterminate', false);

  var HTMLTextAreaElement = html('HTMLTextAreaElement', 'textarea', {
    get type() { return 'textarea'; },
    get value() { return dom.getText.call(this); },
    set value(value) {
      if (this.$default === undefined) this.$default = dom.getText.call(this);
      value = value === null ? '' : String(value).replace(/\r\n?/g, '\n');
      if (dom.getText.call(this) !== value) dom.setText.call(this, value);
    },
    get defaultValue() { return this.$default === undefined ? this.value : this.$default; },
    set defaultValue(value) { if (this.$default === undefined) this.textContent = value; else this.$default = String(value); },
    get textLength() { return this.value.length; }
  });
  mix(HTMLTextAreaElement, control);
  mix(HTMLTextAreaElement, textual);
  reflect(HTMLTextAreaElement, 'text', 'name placeholder autocomplete wrap dirName');
  reflect(HTMLTextAreaElement, 'flag', 'disabled required readOnly');
  reflect(HTMLTextAreaElement, -1, 'maxLength minLength');
  reflect(HTMLTextAreaElement, 2, 'rows');
  reflect(HTMLTextAreaElement, 20, 'cols');

  var HTMLOptionElement = html('HTMLOptionElement', 'option', {
    get value() { var value = getAttr.call(this, 'value'); return value === null ? this.text : value; },
    set value(value) { setAttr(this, 'value', value); },
    get text() { return dom.getText.call(this).replace(/\s+/g, ' ').trim(); },
    set text(value) { this.textContent = value; },
    get label() { return getAttr.call(this, 'label') || this.text; },
    set label(value) { setAttr(this, 'label', value); },
    get selected() { var select = this.closest('select'); return hasAttr.call(this, 'selected') || (!!select && chosen(select).indexOf(this) >= 0); },
    set selected(on) {
      var select = this.closest('select');
      if (on && select && !select.multiple) choose(select, this);
      else setFlag(this, 'selected', !!on);
    },
    get defaultSelected() { return this.$defaultselected === undefined ? hasAttr.call(this, 'selected') : this.$defaultselected; },
    set defaultSelected(on) { this.toggleAttribute('selected', !!on); },
    get index() { var select = this.closest('select'); return select ? dom.byTag.call(select, 'option').indexOf(this) : 0; },
    get form() { return closestForm(this); }
  });
  reflect(HTMLOptionElement, 'flag', 'disabled');
  w.Option.prototype = HTMLOptionElement.prototype;
  reflect(html('HTMLOptGroupElement', 'optgroup'), 'text', 'label');
  reflect(classes.HTMLOptGroupElement, 'flag', 'disabled');
  // The selected options; a drop-down always has one.
  function chosen(select) {
    var options = dom.byTag.call(select, 'option');
    var marked = options.filter(function (option) { return hasAttr.call(option, 'selected'); });
    if (select.multiple) return marked;
    if (marked.length) return marked.slice(-1);
    if (select.$none || select.size > 1) return [];
    return options.filter(function (option) { return !option.disabled; }).slice(0, 1);
  }
  function choose(select, wanted) {
    select.$none = !wanted;
    dom.byTag.call(select, 'option').forEach(function (option) {
      if ((option === wanted) !== hasAttr.call(option, 'selected')) setFlag(option, 'selected', option === wanted);
    });
  }
  class HTMLOptionsCollection extends HTMLCollection {
    get selectedIndex() { return this.$owner.selectedIndex; }
    set selectedIndex(value) { this.$owner.selectedIndex = value; }
    add(option, before) { this.$owner.add(option, before); }
    remove(index) { this.$owner.remove(index); }
  }
  var HTMLSelectElement = html('HTMLSelectElement', 'select', {
    get type() { return this.multiple ? 'select-multiple' : 'select-one'; },
    get options() {
      var self = this;
      return this.$options || (this.$options = live(HTMLOptionsCollection, function () { return dom.byTag.call(self, 'option'); }, self));
    },
    get length() { return dom.byTag.call(this, 'option').length; },
    set length(length) {
      var options = dom.byTag.call(this, 'option');
      options.slice(length).forEach(take);
      for (var i = options.length; i < length; i += 1) place(this, dom.create('option'), null);
    },
    get selectedOptions() { var self = this; return live(HTMLCollection, function () { return chosen(self); }); },
    get selectedIndex() { return dom.byTag.call(this, 'option').indexOf(chosen(this)[0]); },
    set selectedIndex(index) { choose(this, dom.byTag.call(this, 'option')[index] || null); },
    get value() { var option = chosen(this)[0]; return option ? option.value : ''; },
    set value(value) {
      value = String(value);
      choose(this, dom.byTag.call(this, 'option').filter(function (option) { return option.value === value; })[0] || null);
    },
    item: function item(index) { return this.options[index] || null; },
    namedItem: function namedItem(name) { return this.options.namedItem(name); },
    add: function add(option, before) {
      place(typeof before === 'object' && before ? before.parentNode : this, option,
        typeof before === 'number' ? this.options[before] || null : before || null);
    },
    remove: function remove(index) {
      if (index === undefined) take(this);
      else if (this.options[index]) take(this.options[index]);
    },
    showPicker: function showPicker() {}
  });
  mix(HTMLSelectElement, control);
  reflect(HTMLSelectElement, 'text', 'name autocomplete');
  reflect(HTMLSelectElement, 'flag', 'disabled required multiple');
  reflect(HTMLSelectElement, 0, 'size');

  var HTMLButtonElement = html('HTMLButtonElement', 'button', {
    get type() { var type = lower(getAttr.call(this, 'type') || ''); return type === 'button' || type === 'reset' ? type : 'submit'; },
    set type(value) { setAttr(this, 'type', value); }
  });
  mix(HTMLButtonElement, control);
  reflect(HTMLButtonElement, 'text', 'name value formEnctype formMethod formTarget');
  reflect(HTMLButtonElement, 'url', 'formAction');
  reflect(HTMLButtonElement, 'flag', 'disabled formNoValidate');
  html('HTMLLabelElement', 'label', {
    get control() {
      var id = getAttr.call(this, 'for');
      return id !== null ? document.getElementById(id) : this.querySelector('input:not([type=hidden]),select,textarea,button,meter,output,progress');
    },
    get form() { var control = this.control; return control ? control.form || null : null; }
  });
  reflect(classes.HTMLLabelElement, 'text', 'htmlFor:for');
  html('HTMLFieldSetElement', 'fieldset', {
    get type() { return 'fieldset'; },
    get elements() { var self = this; return live(HTMLCollection, function () { return controlsIn(self); }); }
  });
  mix(classes.HTMLFieldSetElement, control);
  reflect(classes.HTMLFieldSetElement, 'text', 'name');
  reflect(classes.HTMLFieldSetElement, 'flag', 'disabled');
  html('HTMLOutputElement', 'output', {
    get type() { return 'output'; },
    get value() { return this.textContent; }, set value(value) { this.textContent = value; }
  });
  mix(classes.HTMLOutputElement, control);
  reflect(classes.HTMLOutputElement, 'text', 'name');
  function meter(name, tag) {
    ['value', 'max', 'min', 'low', 'high', 'optimum'].forEach(function (property) {
      getter(classes[name], property, function () { return Number(getAttr.call(this, property)) || (property === 'max' ? 1 : 0); },
        function (value) { setAttr(this, property, Number(value)); });
    });
    prototypes[tag] = classes[name].prototype;
  }
  html('HTMLProgressElement', 'progress', {
    get position() { return hasAttr.call(this, 'value') ? this.value / this.max : -1; }
  });
  meter('HTMLProgressElement', 'progress');
  html('HTMLMeterElement', 'meter');
  meter('HTMLMeterElement', 'meter');

  function controlsIn(root) {
    return dom.byTag.call(root, '*').filter(function (element) {
      return /^(button|fieldset|input|object|output|select|textarea)$/.test(dom.tag.call(element)) && element.type !== 'image';
    });
  }
  class RadioNodeList extends NodeList {
    get value() {
      for (var i = 0; i < this.length; i += 1) if (this[i].checked) return this[i].value;
      return '';
    }
    set value(value) {
      for (var i = 0; i < this.length; i += 1) if (this[i].value === String(value)) this[i].checked = true;
    }
  }
  class HTMLFormControlsCollection extends HTMLCollection {
    namedItem(name) {
      name = String(name);
      var found = Array.from(this).filter(function (e) { return e.id === name || getAttr.call(e, 'name') === name; });
      return found.length > 1 ? fixed(found, RadioNodeList) : found[0] || null;
    }
  }
  var HTMLFormElement = html('HTMLFormElement', 'form', {
    get elements() {
      var form = this;
      return this.$elements || (this.$elements = live(HTMLFormControlsCollection, function () {
        var inside = controlsIn(form).filter(function (e) { return e.form === form; }), id = form.id;
        if (!id) return inside;
        return inside.concat(dom.byAttribute.call(document, 'form', id).filter(function (e) { return inside.indexOf(e) < 0; }));
      }));
    },
    get length() { return this.elements.length; },
    get action() { return resolve(getAttr.call(this, 'action') || ''); },
    set action(value) { setAttr(this, 'action', value); },
    get method() { return lower(getAttr.call(this, 'method') || 'get') === 'post' ? 'post' : 'get'; },
    set method(value) { setAttr(this, 'method', value); },
    get enctype() { return getAttr.call(this, 'enctype') || 'application/x-www-form-urlencoded'; },
    set enctype(value) { setAttr(this, 'enctype', value); },
    submit: function submit() { w.$iron_submit = this; },
    requestSubmit: function requestSubmit(submitter) {
      if (!hasAttr.call(this, 'novalidate') && !this.checkValidity()) return;
      if (dispatch(this, new w.SubmitEvent('submit', { bubbles: true, cancelable: true, submitter: submitter || null }))) {
        w.$iron_submit = submitter || this;
      }
    },
    reset: function reset() {
      if (!dispatch(this, new Event('reset', { bubbles: true, cancelable: true }))) return;
      Array.from(this.elements).forEach(function (field) {
        if (field.type === 'checkbox' || field.type === 'radio') {
          if (field.$defaultchecked !== undefined) setFlag(field, 'checked', field.$defaultchecked);
        } else if (field.options) {
          Array.from(field.options).forEach(function (option) {
            if (option.$defaultselected !== undefined) setFlag(option, 'selected', option.$defaultselected);
          });
        } else if (field.$default !== undefined) field.value = field.$default || '';
      });
    },
    checkValidity: function checkValidity() {
      return Array.from(this.elements).filter(function (field) { return field.checkValidity && !field.checkValidity(); }).length === 0;
    },
    reportValidity: function reportValidity() { return this.checkValidity(); },
    [Symbol.iterator]: function () { return Array.from(this.elements)[Symbol.iterator](); }
  });
  reflect(HTMLFormElement, 'text', 'name target acceptCharset:accept-charset autocomplete encoding:enctype rel');
  reflect(HTMLFormElement, 'flag', 'noValidate');

  // A click and what it does by itself when nobody stops it.
  function clicked(target, event, hosted) {
    var element = target, undo = null;
    while (element && !/^(a|area|button|input|label|summary)$/.test(dom.tag.call(element) || '')) element = element.parentElement;
    var tag = element ? dom.tag.call(element) : '', type = tag === 'input' || tag === 'button' ? element.type : '';
    if (element && (tag === 'input' || tag === 'button') && element.disabled) return false;
    if (tag === 'input' && type === 'checkbox') {
      element.checked = !element.checked;
      undo = function () { element.checked = !element.checked; };
    } else if (tag === 'input' && type === 'radio') {
      var before = group(element).filter(function (other) { return other.checked; })[0];
      element.checked = true;
      undo = function () { if (before) before.checked = true; else element.checked = false; };
      if (before === element) type = '';
    }
    var go = dispatch(target, event, hosted);
    if (!go) { if (undo) undo(); return false; }
    var aim = (tag === 'button' || type === 'button') && getAttr.call(element, 'popovertarget');
    var popup = aim && element.ownerDocument.getElementById(aim);
    if (hosted) autos.slice().forEach(function (open) { if (open !== popup && !open.contains(target)) open.hidePopover(); });
    if (popup) popup[({ show: 'show', hide: 'hide' }[getAttr.call(element, 'popovertargetaction')] || 'toggle') + 'Popover']();
    // A click of the user: the browser follows links and sends forms itself.
    var href = tag === 'a' || tag === 'area' ? getAttr.call(element, 'href') : null;
    if (hosted && href !== null && /^\s*(#|javascript:)/i.test(href)) { follows(href); return false; }
    if (hosted && !undo && !/^(label|summary)$/.test(tag) && type !== 'reset') return true;
    if (undo && type) {
      dispatch(element, new Event('input', { bubbles: true, composed: true }));
      dispatch(element, new Event('change', { bubbles: true }));
    } else if (type === 'submit' || type === 'image') { if (element.form) element.form.requestSubmit(element); }
    else if (type === 'reset') { if (element.form) element.form.reset(); }
    else if (href !== null) follows(href);
    else if (tag === 'summary') toggleDetails(element);
    else if (tag === 'label') {
      var field = element.control;
      if (field && field !== target && !field.contains(target)) { field.focus(); field.click(); }
      if (hosted) return false;
    }
    return true;
  }
  function toggleDetails(summary) {
    var details = summary.parentElement;
    if (!details || dom.tag.call(details) !== 'details') return;
    details.open = !details.open;
    later(function () { dispatch(details, new w.ToggleEvent('toggle', { newState: details.open ? 'open' : 'closed' })); });
  }

  // ---- SVG ----
  // The value objects pages test for with `instanceof`.
  class SVGAnimatedString { constructor(owner, name) { hidden(this, '$owner', owner); hidden(this, '$name', name); }
    get baseVal() { return getAttr.call(this.$owner, this.$name) || ''; }
    set baseVal(value) { this.$owner.setAttribute(this.$name, value); }
    get animVal() { return this.baseVal; }
  }
  class SVGElement extends Element {
    get tagName() { return dom.tag.call(this); }
    get namespaceURI() { return SVG_NS; }
    get className() { return new SVGAnimatedString(this, 'class'); }
    get ownerSVGElement() { return this.parentElement ? this.parentElement.closest('svg') : null; }
    get viewportElement() { return this.ownerSVGElement; }
  }
  mix(SVGElement, shared);
  handlers(SVGElement);
  reflect(SVGElement, 'text', 'nonce');
  class SVGGraphicsElement extends SVGElement {
    get href() { return new SVGAnimatedString(this, hasAttr.call(this, 'href') ? 'href' : 'xlink:href'); }
    getBBox() { var b = box(this); return new DOMRect(0, 0, b[2], b[3]); }
    getCTM() { return null; }
    getScreenCTM() { return null; }
  }
  class SVGSVGElement extends SVGGraphicsElement {
    createSVGPoint() { return new DOMPoint(); }
    // Feature tests look for it before trusting SVG.
    createSVGRect() { return new DOMRect(0, 0, 0, 0); }
    getElementById(id) { return dom.getElementById.call(this, String(id)); }
  }
  class SVGGeometryElement extends SVGGraphicsElement {
    getTotalLength() { return 0; }
    getPointAtLength() { return new DOMPoint(); }
  }
  class SVGPathElement extends SVGGeometryElement {}
  class MathMLElement extends Element {
    get tagName() { return dom.tag.call(this); }
    get namespaceURI() { return MATH_NS; }
  }
  mix(MathMLElement, shared);
  handlers(MathMLElement);
  prototypes['math:*'] = MathMLElement.prototype;
  // XML names keep their case.
  class XMLElement extends Element {
    get localName() { var tag = dom.tag.call(this); return tag.slice(tag.indexOf(':') + 1); }
    get tagName() { return dom.tag.call(this); }
    get namespaceURI() {
      for (var e = this; e && e.nodeType === 1; e = e.parentNode) {
        var ns = e.getAttribute('xmlns');
        if (ns !== null) return ns || null;
      }
      return null;
    }
  }
  prototypes['xml:*'] = XMLElement.prototype;
  // The interface of each SVG tag, which scripts test with `instanceof`.
  var svgInterfaces = {};
  words('a:A:G circle:Circle:S ellipse:Ellipse:S line:Line:S polygon:Polygon:S polyline:Polyline:S rect:Rect:S ' +
    'g:G:G defs:Defs:G image:Image:G use:Use:G symbol:Symbol:G text:Text:G tspan:TSpan:G textPath:TextPath:G ' +
    'foreignObject:ForeignObject:G switch:Switch:G clipPath:ClipPath:E mask:Mask:E pattern:Pattern:E marker:Marker:E ' +
    'linearGradient:LinearGradient:E radialGradient:RadialGradient:E stop:Stop:E filter:Filter:E style:Style:E ' +
    'script:Script:E title:Title:E desc:Desc:E metadata:Metadata:E animate:Animate:E animateMotion:AnimateMotion:E ' +
    'animateTransform:AnimateTransform:E set:Set:E view:View:E').forEach(function (entry) {
    var part = entry.split(':');
    var base = part[2] === 'S' ? SVGGeometryElement : part[2] === 'G' ? SVGGraphicsElement : SVGElement;
    var type = class extends base {};
    var name = 'SVG' + part[1] + 'Element';
    Object.defineProperty(type, 'name', { value: name, configurable: true });
    svgInterfaces[name] = type;
  });
  prototypes['svg:*'] = SVGElement.prototype;
  prototypes['svg:svg'] = SVGSVGElement.prototype;
  prototypes['svg:path'] = SVGPathElement.prototype;
  words('circle ellipse line polygon polyline rect').forEach(function (t) { prototypes['svg:' + t] = SVGGeometryElement.prototype; });
  words('a g defs image use symbol text tspan textPath foreignObject switch').forEach(function (t) { prototypes['svg:' + t] = SVGGraphicsElement.prototype; });
  Object.keys(svgInterfaces).forEach(function (name) {
    var tag = name.slice(3, -7);
    tag = tag === 'TSpan' ? 'tspan' : tag[0].toLowerCase() + tag.slice(1);
    prototypes['svg:' + tag] = svgInterfaces[name].prototype;
  });

  // ---- scripts and what else loads ----
  // Scripts the page adds: those the host must bring wait in `wanted`.
  var wanted = [], currentScript = null;
  function runScript(script) {
    if (script.$ran || !script.isConnected) return;
    var type = lower(getAttr.call(script, 'type') || '').trim(), module = type === 'module';
    if (hasAttr.call(script, 'nomodule') ||
        !/^(|module|(text|application)\/(x-)?(java|ecma)script)$/.test(type)) return;
    var src = getAttr.call(script, 'src'), code = dom.getText.call(script);
    if (src === null && !code) return;
    script.$ran = true;
    if (src !== null || module) {
      script.$given = true;
      wanted.push([script, src === null ? '' : resolve(src), module, code]);
      return;
    }
    var before = currentScript;
    currentScript = script;
    try { (0, eval)(code); } catch (error) { report(error, 'script'); }
    currentScript = before;
  }
  w.$iron_wants = function () { return wanted.length > 0; };
  w.$iron_scripts = function () { return wanted.splice(0); };
  // The host is about to run a script of the document; false if it must not.
  w.$iron_script = function (script, module) {
    if ((script.$ran && !script.$given) || !script.isConnected) return false;
    script.$ran = true;
    currentScript = module ? null : script;
    return true;
  };
  w.$iron_script_done = function (script, event) {
    currentScript = null;
    if (event) dispatch(script, new Event(event), true);
  };
  // A script of the host's failed: false if the page deals with it.
  w.$iron_failed = function (error) {
    return dispatch(w, new w.ErrorEvent('error', { message: 'Uncaught ' + error, error: error, cancelable: true }));
  };
  // Images and style sheets are the browser's to bring, once scripts rest:
  // the page hears that they arrived without waiting for it.
  // An <img> waits for its picture: the event loop brings it and answers.
  var pictures = [];
  function fetchPicture(element) {
    element.$loading = true;
    if (pictures.indexOf(element) < 0) pictures.push(element);
  }
  w.$iron_next_picture = function () { return pictures.shift() || null; };
  w.$iron_picture_done = function (element, ok) {
    element.$loading = false;
    element.$fetched = true;
    var waiting = element.$decoding || [];
    element.$decoding = null;
    waiting.forEach(function (pair) {
      if (ok) pair[0](); else pair[1](new DOMException('The picture cannot be decoded.', 'EncodingError'));
    });
    dispatch(element, new Event(ok ? 'load' : 'error'), true);
  };
  function loaded(element) {
    element.$loading = true;
    later(function () {
      if (!element.$loading) return;
      element.$loading = false;
      dispatch(element, new Event('load'));
    });
  }
  function changedSource(element, name) {
    var tag = dom.tag.call(element);
    // A new size empties a canvas at once, drawn on again or not.
    if (tag === 'canvas' && (name === 'width' || name === 'height') && element.$context) element.$context.$size();
    if (tag === 'script' && name === 'src') runScript(element);
    else if (tag === 'img' && name === 'src') fetchPicture(element);
    else if ((tag === 'video' || tag === 'audio') && name === 'src') element.load();
    else if (((tag === 'link' && name === 'href') || (tag === 'iframe' && name === 'src')) && element.isConnected) loaded(element);
  }

  // ---- address and history ----
  var here;
  try { here = new URL(w.$iron_url); } catch (error) { here = new URL('about:blank'); }
  w.$iron_navigate = w.$iron_pushed = w.$iron_submit = undefined;
  function navigate(url) {
    url = String(url);
    var to;
    if (/^\s*javascript:/i.test(url)) {
      try { (0, eval)(decodeURIComponent(url.replace(/^\s*javascript:/i, ''))); } catch (error) { report(error, 'javascript:'); }
      return;
    }
    try { to = new URL(url, document.baseURI); } catch (error) { throw domError('SyntaxError', "'" + url + "' is not a valid URL"); }
    if (to.hash && to.href.split('#')[0] === here.href.split('#')[0]) return toHash(to);
    w.$iron_navigate = url;
  }
  function toHash(to) {
    if (to.href === here.href) return;
    var old = here.href;
    entries.splice(entry + 1);
    entries.push({ url: to.href, state: null });
    entry = entries.length - 1;
    here = to;
    w.$iron_pushed = to.href;
    var target = document.getElementById(decodeURIComponent(to.hash.slice(1)));
    if (target) target.scrollIntoView();
    later(function () { dispatch(w, new w.HashChangeEvent('hashchange', { oldURL: old, newURL: to.href })); });
  }
  function follows(href) { navigate(href); }
  class Location {
    constructor() { illegal(); }
    get href() { return here.href; }
    set href(url) { navigate(url); }
    get origin() { return here.origin; }
    get ancestorOrigins() { return { length: 0 }; }
    assign(url) { navigate(url); }
    replace(url) { navigate(url); }
    reload() { w.$iron_navigate = here.href; }
    toString() { return here.href; }
  }
  ['protocol', 'host', 'hostname', 'port', 'pathname', 'search', 'hash'].forEach(function (part) {
    getter(Location, part, function () { return here[part]; }, function (value) {
      var url = new URL(here.href);
      url[part] = value;
      if (part === 'hash') toHash(url); else navigate(url.href);
    });
  });
  var location = make(Location);

  var entries = [{ url: here.href, state: null }], entry = 0;
  function push(state, url, replace) {
    if (url !== undefined && url !== null) {
      var to = new URL(String(url), document.baseURI);
      if (to.origin !== here.origin) throw domError('SecurityError', 'the URL is of another origin');
      here = to;
      w.$iron_pushed = String(url);
    }
    var next = { url: here.href, state: state === undefined ? null : structuredClone(state) };
    if (replace) entries[entry] = next;
    else { entries.splice(entry + 1); entries.push(next); entry += 1; }
  }
  // shortcut: only within the page; the browser's own history is its buttons'.
  function travel(by) {
    if (!by) return location.reload();
    if (!entries[entry + by]) return;
    later(function () {
      var to = entries[entry + by], old = here.href;
      if (!to) return;
      entry += by;
      here = new URL(to.url);
      w.$iron_pushed = to.url;
      dispatch(w, new w.PopStateEvent('popstate', { state: to.state }));
      if (old.split('#')[0] === to.url.split('#')[0] && old !== to.url) {
        dispatch(w, new w.HashChangeEvent('hashchange', { oldURL: old, newURL: to.url }));
      }
    });
  }
  // The Navigation API over the same entries. shortcut: `navigate` fires for
  // calls on this object only; a followed link loads its page as before.
  class Navigation extends w.EventTarget {
    entries() {
      return entries.map(function (e, i) {
        return { url: e.url, key: 'k' + i, id: 'i' + i, index: i, sameDocument: true,
          getState: function () { return e.state === null ? undefined : structuredClone(e.state); } };
      });
    }
    get currentEntry() { return this.entries()[entry]; }
    get canGoBack() { return entry > 0; }
    get canGoForward() { return entry + 1 < entries.length; }
    get transition() { return null; }
    navigate(url, options) {
      var to = new URL(url, here.href), o = options || {}, handlers = [], stopped = false, from = this.currentEntry;
      var replace = o.history === 'replace';
      var event = new w.Event('navigate', { cancelable: true });
      Object.assign(event, { navigationType: replace ? 'replace' : 'push', canIntercept: to.origin === here.origin,
        userInitiated: false, hashChange: to.href.split('#')[0] === here.href.split('#')[0] && !!to.hash,
        formData: null, downloadRequest: null, info: o.info,
        destination: { url: to.href, sameDocument: false, getState: function () { return o.state; } },
        intercept: function (how) { stopped = true; if (how && how.handler) handlers.push(how.handler); },
        signal: new w.AbortController().signal, scroll: function () {} });
      var done;
      if (!this.dispatchEvent(event)) done = Promise.reject(new DOMException('The navigation was cancelled.', 'AbortError'));
      else if (stopped || event.hashChange) {
        push(o.state, to.href, replace);
        this.$changed(replace ? 'replace' : 'push', from);
        done = Promise.all(handlers.map(function (h) { return h(); }));
      } else {
        if (replace) location.replace(to.href); else location.assign(to.href);
        done = new Promise(function () {});
      }
      var self = this, finished = done.then(function () { return self.currentEntry; });
      return { committed: finished, finished: finished };
    }
    $changed(type, from) {
      var event = new w.Event('currententrychange');
      event.navigationType = type; event.from = from;
      this.dispatchEvent(event);
    }
    updateCurrentEntry(options) { entries[entry].state = structuredClone(options.state); this.$changed(null, this.currentEntry); }
    reload() { location.reload(); }
    back() { travel(-1); return this.$gone(); }
    forward() { travel(1); return this.$gone(); }
    traverseTo(key) { travel(Number(String(key).slice(1)) - entry); return this.$gone(); }
    $gone() { var p = Promise.resolve(this.currentEntry); return { committed: p, finished: p }; }
  }
  w.navigation = new Navigation();
  class History {
    constructor() { illegal(); }
    get length() { return entries.length; }
    get state() { return entries[entry].state; }
    pushState(state, _, url) { push(state, url, false); }
    replaceState(state, _, url) { push(state, url, true); }
    back() { travel(-1); }
    forward() { travel(1); }
    go(by) { travel(Number(by) || 0); }
  }
  History.prototype.scrollRestoration = 'auto';

  // ---- Document ----
  var cookies = new Map(), cookieWrites = [];
  // The host gives what the jar holds and takes what the page wrote.
  w.$iron_cookies = function (jar) {
    if (jar === undefined) return cookieWrites.splice(0);
    cookies = new Map(jar.split('; ').filter(Boolean).map(function (pair) {
      var at = pair.indexOf('=');
      return at < 0 ? ['', pair] : [pair.slice(0, at), pair.slice(at + 1)];
    }));
  };
  function sheetsIn(root) {
    var sheets = dom.query.call(root, 'style,link[rel~=stylesheet]', false).map(sheetOf)
      .filter(function (sheet) { return sheet && !sheet.$made; });
    sheets.item = function (i) { return sheets[i] || null; };
    return sheets;
  }
  function childOf(node, tag) {
    for (var c = node && dom.firstElementChild.call(node); c; c = dom.nextElementSibling.call(c)) {
      if (dom.tag.call(c) === tag) return c;
    }
    return null;
  }
  class Document extends Node {
    constructor() { return newDocument(null); }
    get documentElement() { return dom.firstElementChild.call(this); }
    get head() { return childOf(this.documentElement, 'head'); }
    get body() { return childOf(this.documentElement, 'body') || childOf(this.documentElement, 'frameset'); }
    set body(body) { if (this.body) this.body.replaceWith(body); else this.documentElement.append(body); }
    get title() {
      var title = dom.byTag.call(this, 'title')[0];
      return title ? title.textContent.replace(/\s+/g, ' ').trim() : '';
    }
    set title(value) {
      var title = dom.byTag.call(this, 'title')[0];
      if (!title && this.head) title = place(this.head, dom.create('title'), null);
      if (title) title.textContent = value;
    }
    get doctype() { return dom.childNodes.call(this).filter(function (node) { return node.nodeType === 10; })[0] || null; }
    get location() { return this === document ? location : null; }
    set location(url) { navigate(url); }
    get defaultView() { return this === document ? w : null; }
    get URL() { return this === document ? here.href : 'about:blank'; }
    get documentURI() { return this.URL; }
    get baseURI() {
      var base = dom.query.call(document, 'base[href]', true);
      try { return base ? new URL(getAttr.call(base, 'href'), here.href).href : here.href; } catch (error) { return here.href; }
    }
    get domain() { return here.hostname; }
    set domain(_) {}
    get referrer() { return ''; }
    get cookie() {
      return Array.from(cookies, function (pair) { return pair[0] ? pair[0] + '=' + pair[1] : pair[1]; }).join('; ');
    }
    set cookie(text) {
      text = String(text);
      cookieWrites.push(text);
      var parts = text.split(';'), pair = parts[0].trim(), at = pair.indexOf('=');
      var name = at < 0 ? '' : pair.slice(0, at).trim(), value = at < 0 ? pair : pair.slice(at + 1).trim();
      var ended = parts.slice(1).some(function (part) {
        var option = /^\s*(max-age|expires)\s*=\s*(.*)$/i.exec(part);
        return option && (option[1].toLowerCase() === 'max-age' ? Number(option[2]) <= 0 : Date.parse(option[2]) < Date.now());
      });
      if (ended) cookies.delete(name); else cookies.set(name, value);
    }
    get readyState() { return this === document ? readyState : 'complete'; }
    get visibilityState() { return 'visible'; }
    get hidden() { return false; }
    get characterSet() { return 'UTF-8'; }
    get contentType() { return 'text/html'; }
    get compatMode() { return this === document && dom.quirks() ? 'BackCompat' : 'CSS1Compat'; }
    get lastModified() { return new Date(performance.timeOrigin).toLocaleString('en-US'); }
    get dir() { return this.documentElement.dir; }
    set dir(value) { this.documentElement.dir = value; }
    get designMode() { return 'off'; }
    get currentScript() { return this === document ? currentScript : null; }
    get activeElement() { return focused && focused.isConnected ? retarget(focused) : this.body; }
    get scrollingElement() { return this.documentElement; }
    get fullscreenElement() { return null; }
    get fullscreenEnabled() { return false; }
    get pointerLockElement() { return null; }
    get pictureInPictureElement() { return null; }
    get styleSheets() { return sheetsIn(this); }
    get fonts() { return fonts; }
    get timeline() { return { currentTime: performance.now() }; }
    get implementation() { return implementation; }
    hasFocus() { return true; }
    getElementById(id) { return dom.getElementById.call(this, String(id)); }
    getElementsByName(name) {
      var self = this;
      return live(NodeList, function () { return dom.byAttribute.call(self, 'name', String(name)); });
    }
    createElement(tag, options) { return createElement(tag, options); }
    createElementNS(ns, tag, options) {
      tag = String(tag);
      tag = tag.slice(tag.indexOf(':') + 1);
      if (ns === SVG_NS) return dom.create(tag, 'svg');
      if (ns === MATH_NS) return dom.create(tag, 'math');
      return createElement(tag, options);
    }
    createTextNode(text) { return dom.createText(String(text)); }
    createCDATASection(text) { return dom.createText(String(text)); }
    createComment(text) { return dom.createComment(String(text)); }
    createDocumentFragment() { return dom.create('#fragment'); }
    createAttribute(name) { return attr(lower(name), '', null); }
    createAttributeNS(_, name) { return attr(String(name), '', null); }
    createEvent(name) {
      var Class = { event: 'Event', events: 'Event', htmlevents: 'Event', customevent: 'CustomEvent', uievent: 'UIEvent',
        uievents: 'UIEvent', mouseevent: 'MouseEvent', mouseevents: 'MouseEvent', keyboardevent: 'KeyboardEvent',
        messageevent: 'MessageEvent', focusevent: 'FocusEvent' }[lower(name)];
      if (!Class) throw domError('NotSupportedError', "'" + name + "' is not supported");
      return new w[Class]('');
    }
    createRange() { return new Range(); }
    evaluate(expression, context, resolver, type) { return xpath().evaluate(expression, context || this, type); }
    createExpression(expression) { return xpath().compile(expression); }
    createNSResolver(node) { return node; }
    createTreeWalker(root, show, filter) { return new TreeWalker(root, show, filter); }
    createNodeIterator(root, show, filter) { return new NodeIterator(root, show, filter); }
    importNode(node, deep) {
      var copy = dom.clone.call(node, deep === true || !!(deep && !deep.selfOnly));
      if (customs) eachElement(copy, upgrade);
      return copy;
    }
    adoptNode(node) { take(node); return node; }
    elementFromPoint(x, y) { return dom.fromPoint(Number(x) || 0, Number(y) || 0); }
    caretRangeFromPoint(x, y) {
      var at = textAt(Number(x) || 0, Number(y) || 0);
      if (!at) return null;
      var range = document.createRange();
      range.setStart(at[0], at[1]);
      range.collapse(true);
      return range;
    }
    caretPositionFromPoint(x, y) {
      var at = textAt(Number(x) || 0, Number(y) || 0);
      return at && { offsetNode: at[0], offset: at[1], getClientRect: function () { return textRects(at[0], at[1], at[1])[0] || null; } };
    }
    elementsFromPoint(x, y) {
      var out = [];
      for (var e = this.elementFromPoint(x, y); e; e = e.parentElement) out.push(e);
      return out;
    }
    getSelection() { return selection; }
    execCommand() { return false; }
    queryCommandSupported() { return false; }
    queryCommandEnabled() { return false; }
    exitFullscreen() { return Promise.reject(new TypeError('not in full screen')); }
    exitPointerLock() {}
    getAnimations() { return Array.from(running); }
    open() { return this; }
    close() {}
    // Written after the running script, or at the end of the page.
    write() {
      var fragment = dom.parse(list.join.call(arguments, ''), this.body), last = dom.lastChild.call(fragment);
      if (!last) return;
      if (currentScript && currentScript.isConnected) {
        var after = currentScript.$wrote && currentScript.$wrote.isConnected ? currentScript.$wrote : currentScript;
        currentScript.$wrote = last;
        place(after.parentNode, fragment, after.nextSibling);
      } else place(this.body, fragment, null);
    }
    writeln() { this.write(list.join.call(arguments, '') + '\n'); }
    // shortcut: no pictures in between; the page changes at once.
    startViewTransition(update) {
      var done = Promise.resolve(typeof update === 'function' ? update() : update && update.update && update.update());
      return { updateCallbackDone: done, ready: done, finished: done, skipTransition: function () {} };
    }
  }
  Document.prototype.charset = Document.prototype.inputEncoding = 'UTF-8';
  mix(Document, parentNode);
  mix(Document, byName);
  mix(Document, adopting);
  natives(Document, 'firstElementChild lastElementChild');
  handlers(Document);
  getter(Document, 'onreadystatechange', function () { return this.$onready || null; }, function (f) { this.$onready = f; });
  [['forms', 'form'], ['images', 'img'], ['scripts', 'script'], ['links', 'a[href],area[href]'],
    ['anchors', 'a[name]'], ['embeds', 'embed']].forEach(function (pair) {
    getter(Document, pair[0], function () {
      var self = this, slot = '$' + pair[0];
      return this[slot] || (this[slot] = live(HTMLCollection, function () { return dom.query.call(self, pair[1], false); }));
    });
  });
  // shortcut: `document.all(name)` cannot be called; `namedItem` does the same.
  class HTMLAllCollection extends HTMLCollection {}
  getter(Document, 'all', function () {
    var self = this;
    if (this.$all === undefined) {
      this.$all = live(HTMLAllCollection, function () { return dom.byTag.call(self, '*'); });
      if (this === document) this.$all = dom.all(this.$all);
    }
    return this.$all;
  });
  class HTMLDocument extends Document {}
  class XMLDocument extends Document {}
  // Another document: a detached tree that says it is one.
  function newDocument(root, holder) {
    var other = holder || dom.create('#fragment');
    others = true;
    Object.setPrototypeOf(other, HTMLDocument.prototype);
    Object.defineProperty(other, 'nodeType', { value: 9 });
    if (root) dom.insert.call(other, root, null);
    return other;
  }
  // The element an outsider sees focused: the host, not what is in its shadow.
  function retarget(element) {
    for (var root = dom.root.call(element); root instanceof ShadowRoot; root = dom.root.call(element)) element = root.host;
    return element;
  }
  var implementation = {
    createHTMLDocument: function (title) {
      var other = newDocument(null, dom.parseDocument('<!DOCTYPE html>'));
      if (title !== undefined) other.title = title;
      return other;
    },
    createDocument: function (_, name) { return newDocument(name ? dom.create(lower(name)) : null); },
    createDocumentType: function (name, id, system) { return dom.createDoctype(String(name), String(id), String(system)); },
    hasFeature: function () { return true; }
  };
  class DOMParser {
    parseFromString(text, type) {
      if (type === 'text/html') return newDocument(null, dom.parseDocument(String(text)));
      var parsed = dom.parseXml(String(text));
      return newDocument(dom.firstElementChild.call(parsed));
    }
  }
  class XMLSerializer {
    serializeToString(node) { return node.nodeType === 9 ? dom.getHtml.call(node, false) : dom.getHtml.call(node, true); }
  }
  // Fonts are the system's: always there.
  class FontFace {
    constructor(family) { this.family = family; this.status = 'loaded'; this.loaded = Promise.resolve(this); }
    load() { return this.loaded; }
  }
  var fonts = Object.assign(Object.create(EventTarget.prototype), {
    status: 'loaded', size: 0, ready: null,
    add: function () { return fonts; }, delete: function () { return false; }, clear: function () {},
    check: function () { return true; }, load: function () { return Promise.resolve([]); }, forEach: function () {}
  });
  fonts.ready = Promise.resolve(fonts);

  // ---- walking the tree ----
  var NodeFilter = { FILTER_ACCEPT: 1, FILTER_REJECT: 2, FILTER_SKIP: 3, SHOW_ALL: 0xffffffff, SHOW_ELEMENT: 1,
    SHOW_ATTRIBUTE: 2, SHOW_TEXT: 4, SHOW_COMMENT: 128, SHOW_DOCUMENT: 256, SHOW_DOCUMENT_FRAGMENT: 1024 };
  function judge(walker, node) {
    if (!(walker.whatToShow >>> (node.nodeType - 1) & 1)) return 3;
    var filter = walker.filter;
    if (!filter) return 1;
    var result = typeof filter === 'function' ? filter(node) : filter.acceptNode(node);
    return result === true ? 1 : Number(result) || 3;
  }
  // The next node in document order, not going into `node` when `skip`.
  function following(node, root, skip) {
    if (!skip && node.firstChild) return node.firstChild;
    for (; node && node !== root; node = node.parentNode) if (node.nextSibling) return node.nextSibling;
    return null;
  }
  function preceding(node, root) {
    if (node === root) return null;
    var before = node.previousSibling;
    if (!before) return node.parentNode;
    while (before.lastChild) before = before.lastChild;
    return before;
  }
  class TreeWalker {
    constructor(root, show, filter) {
      if (!(root instanceof Node)) throw new TypeError('the root is not a Node');
      this.root = this.currentNode = root;
      this.whatToShow = show === undefined || show === null ? 0xffffffff : show >>> 0;
      this.filter = filter || null;
    }
    nextNode() {
      var node = this.currentNode, skip = false;
      while ((node = following(node, this.root, skip))) {
        var verdict = judge(this, node);
        if (verdict === 1) return this.currentNode = node;
        skip = verdict === 2;
      }
      return null;
    }
    previousNode() {
      var node = this.currentNode;
      while ((node = preceding(node, this.root))) {
        // Nothing inside a rejected ancestor counts.
        for (var up = node.parentNode, top = null; up && up !== this.root; up = up.parentNode) if (judge(this, up) === 2) top = up;
        if (top) { node = top; continue; }
        if (judge(this, node) === 1) return this.currentNode = node;
      }
      return null;
    }
    parentNode() {
      for (var node = this.currentNode; node && node !== this.root;) {
        node = node.parentNode;
        if (node && judge(this, node) === 1) return this.currentNode = node;
      }
      return null;
    }
    $child(from, next) {
      for (var node = this.currentNode[from]; node; node = node[next]) {
        var verdict = judge(this, node);
        if (verdict === 1) return this.currentNode = node;
        if (verdict === 3 && node[from]) {
          var kept = this.currentNode;
          this.currentNode = node;
          var found = this.$child(from, next);
          if (found) return found;
          this.currentNode = kept;
        }
      }
      return null;
    }
    firstChild() { return this.$child('firstChild', 'nextSibling'); }
    lastChild() { return this.$child('lastChild', 'previousSibling'); }
    $sibling(next, from) {
      var node = this.currentNode;
      while (node && node !== this.root) {
        for (var other = node[next]; other; other = other[next]) {
          var verdict = judge(this, other);
          if (verdict === 1) return this.currentNode = other;
          if (verdict === 3 && other[from]) {
            var kept = this.currentNode;
            this.currentNode = other;
            var found = this.$child(from, next);
            if (found) return found;
            this.currentNode = kept;
          }
        }
        node = node.parentNode;
        if (!node || node === this.root || judge(this, node) === 1) return null;
      }
      return null;
    }
    nextSibling() { return this.$sibling('nextSibling', 'firstChild'); }
    previousSibling() { return this.$sibling('previousSibling', 'lastChild'); }
  }
  class NodeIterator {
    constructor(root, show, filter) {
      this.root = this.referenceNode = root;
      this.pointerBeforeReferenceNode = true;
      this.whatToShow = show === undefined || show === null ? 0xffffffff : show >>> 0;
      this.filter = filter || null;
    }
    nextNode() {
      var node = this.pointerBeforeReferenceNode ? this.referenceNode : following(this.referenceNode, this.root);
      while (node && judge(this, node) !== 1) node = following(node, this.root);
      if (node) { this.referenceNode = node; this.pointerBeforeReferenceNode = false; }
      return node;
    }
    previousNode() {
      var node = this.pointerBeforeReferenceNode ? preceding(this.referenceNode, this.root) : this.referenceNode;
      while (node && judge(this, node) !== 1) node = preceding(node, this.root);
      if (node) { this.referenceNode = node; this.pointerBeforeReferenceNode = true; }
      return node;
    }
    detach() {}
  }

  // ---- ranges and the selection ----
  function indexOf(node) {
    var at = 0;
    while ((node = node.previousSibling)) at += 1;
    return at;
  }
  function sizeOf(node) { return dom.getData.call(node) !== null ? dom.getData.call(node).length : dom.childNodes.call(node).length; }
  // Order of two points of one tree: -1, 0 or 1.
  function comparePoints(a, i, b, j) {
    if (a === b) return i < j ? -1 : i > j ? 1 : 0;
    if (dom.contains.call(a, b)) {
      for (var child = b; child.parentNode !== a;) child = child.parentNode;
      return indexOf(child) < i ? 1 : -1;
    }
    if (dom.contains.call(b, a)) return -comparePoints(b, j, a, i);
    return dom.before.call(a, b) ? -1 : 1;
  }
  class Range {
    constructor() {
      this.startContainer = this.endContainer = document;
      this.startOffset = this.endOffset = 0;
    }
    get collapsed() { return this.startContainer === this.endContainer && this.startOffset === this.endOffset; }
    get commonAncestorContainer() {
      var node = this.startContainer;
      while (!dom.contains.call(node, this.endContainer)) node = node.parentNode;
      return node;
    }
    setStart(node, offset) {
      if (offset > sizeOf(node)) throw domError('IndexSizeError');
      this.startContainer = node; this.startOffset = offset;
      if (dom.root.call(node) !== dom.root.call(this.endContainer) ||
          comparePoints(node, offset, this.endContainer, this.endOffset) > 0) this.collapse(true);
    }
    setEnd(node, offset) {
      if (offset > sizeOf(node)) throw domError('IndexSizeError');
      this.endContainer = node; this.endOffset = offset;
      if (dom.root.call(node) !== dom.root.call(this.startContainer) ||
          comparePoints(this.startContainer, this.startOffset, node, offset) > 0) this.collapse(false);
    }
    setStartBefore(node) { this.setStart(node.parentNode, indexOf(node)); }
    setStartAfter(node) { this.setStart(node.parentNode, indexOf(node) + 1); }
    setEndBefore(node) { this.setEnd(node.parentNode, indexOf(node)); }
    setEndAfter(node) { this.setEnd(node.parentNode, indexOf(node) + 1); }
    collapse(start) {
      if (start) { this.endContainer = this.startContainer; this.endOffset = this.startOffset; }
      else { this.startContainer = this.endContainer; this.startOffset = this.endOffset; }
    }
    selectNode(node) {
      this.startContainer = this.endContainer = node.parentNode;
      this.startOffset = indexOf(node); this.endOffset = this.startOffset + 1;
    }
    selectNodeContents(node) { this.startContainer = this.endContainer = node; this.startOffset = 0; this.endOffset = sizeOf(node); }
    cloneRange() { return Object.assign(new Range(), this); }
    compareBoundaryPoints(how, other) {
      var mine = how === 0 || how === 3 ? ['startContainer', 'startOffset'] : ['endContainer', 'endOffset'];
      var its = how === 0 || how === 1 ? ['startContainer', 'startOffset'] : ['endContainer', 'endOffset'];
      return comparePoints(this[mine[0]], this[mine[1]], other[its[0]], other[its[1]]);
    }
    comparePoint(node, offset) {
      if (comparePoints(node, offset, this.startContainer, this.startOffset) < 0) return -1;
      return comparePoints(node, offset, this.endContainer, this.endOffset) > 0 ? 1 : 0;
    }
    isPointInRange(node, offset) { return dom.root.call(node) === dom.root.call(this.startContainer) && this.comparePoint(node, offset) === 0; }
    intersectsNode(node) {
      var parent = node.parentNode;
      if (!parent) return true;
      var at = indexOf(node);
      return comparePoints(parent, at, this.endContainer, this.endOffset) < 0 &&
        comparePoints(parent, at + 1, this.startContainer, this.startOffset) > 0;
    }
    // Copies the range into a fragment, and empties it when `cut`.
    $contents(cut) {
      var range = this, out = dom.create('#fragment'), common = this.commonAncestorContainer;
      function visit(child, into) {
        if (!range.intersectsNode(child) && child !== range.startContainer && child !== range.endContainer) return;
        var data = dom.getData.call(child);
        if (data !== null) {
          var from = child === range.startContainer ? range.startOffset : 0;
          var to = child === range.endContainer ? range.endOffset : data.length;
          var part = dom.clone.call(child, false);
          part.data = data.slice(from, to);
          place(into, part, null);
          if (cut) cut.push(to - from === data.length ? [child] : [child, data.slice(0, from) + data.slice(to)]);
        } else if (dom.contains.call(child, range.startContainer) || dom.contains.call(child, range.endContainer)) {
          var copy = place(into, dom.clone.call(child, false), null);
          dom.childNodes.call(child).forEach(function (inner) { visit(inner, copy); });
        } else {
          place(into, dom.clone.call(child, true), null);
          if (cut) cut.push([child]);
        }
      }
      if (dom.getData.call(common) !== null) visit(common, out);
      else dom.childNodes.call(common).forEach(function (child) { visit(child, out); });
      return out;
    }
    cloneContents() { return this.$contents(null); }
    extractContents() {
      var cut = [], out = this.$contents(cut);
      cut.forEach(function (c) { if (c.length > 1) c[0].data = c[1]; else take(c[0]); });
      this.collapse(true);
      return out;
    }
    deleteContents() { this.extractContents(); }
    insertNode(node) {
      var at = this.startContainer;
      if (at.nodeType === 3) place(at.parentNode, node, this.startOffset ? at.splitText(this.startOffset) : at);
      else place(at, node, dom.childNodes.call(at)[this.startOffset] || null);
      if (this.collapsed && node.parentNode) this.setEndAfter(node);
    }
    surroundContents(parent) { place(parent, this.extractContents(), null); this.insertNode(parent); this.selectNode(parent); }
    createContextualFragment(html) {
      var at = this.startContainer;
      if (at.nodeType !== 1) at = at.parentElement;
      return dom.parse(String(html), !at || at === document.documentElement ? document.body : at);
    }
    getBoundingClientRect() {
      var list = this.$textRects();
      if (!list.length) {
        var node = this.commonAncestorContainer;
        if (node.nodeType === 3) node = node.parentNode;
        return node.getBoundingClientRect ? node.getBoundingClientRect() : new DOMRect();
      }
      var l = Math.min.apply(null, list.map(function (r) { return r.left; }));
      var t = Math.min.apply(null, list.map(function (r) { return r.top; }));
      return new DOMRect(l, t, Math.max.apply(null, list.map(function (r) { return r.right; })) - l,
        Math.max.apply(null, list.map(function (r) { return r.bottom; })) - t);
    }
    getClientRects() {
      var list = this.$textRects();
      if (!list.length) {
        var rect = this.getBoundingClientRect();
        if (rect.width || rect.height) list = [rect];
      }
      list.item = function (i) { return list[i] || null; };
      return list;
    }
    $textRects() {
      var range = this, out = [];
      (function walk(node) {
        if (node.nodeType === 3) {
          var from = node === range.startContainer ? range.startOffset : 0;
          var to = node === range.endContainer ? range.endOffset : node.length;
          if (from < to || range.collapsed) out.push.apply(out, textRects(node, from, to));
          return;
        }
        for (var c = node.firstChild; c; c = c.nextSibling) if (range.intersectsNode(c)) walk(c);
      })(range.commonAncestorContainer);
      return out;
    }
    toString() {
      if (this.startContainer === this.endContainer && this.startContainer.nodeType === 3) {
        return this.startContainer.data.slice(this.startOffset, this.endOffset);
      }
      return dom.getText.call(this.cloneContents());
    }
    detach() {}
  }
  Object.assign(Range, { START_TO_START: 0, START_TO_END: 1, END_TO_END: 2, END_TO_START: 3 });
  class Selection {
    constructor() { illegal(); }
    get rangeCount() { return this.$range ? 1 : 0; }
    get isCollapsed() { return !this.$range || this.$range.collapsed; }
    get type() { return !this.$range ? 'None' : this.$range.collapsed ? 'Caret' : 'Range'; }
    get anchorNode() { return this.$range ? this.$range.startContainer : null; }
    get anchorOffset() { return this.$range ? this.$range.startOffset : 0; }
    get focusNode() { return this.$range ? this.$range.endContainer : null; }
    get focusOffset() { return this.$range ? this.$range.endOffset : 0; }
    getRangeAt(index) { if (index !== 0 || !this.$range) throw domError('IndexSizeError'); return this.$range; }
    $set(range) {
      this.$range = range;
      later(function () { dispatch(document, new Event('selectionchange')); });
    }
    addRange(range) { if (!this.$range) this.$set(range); }
    removeRange(range) { if (range === this.$range) this.$set(null); }
    removeAllRanges() { if (this.$range) this.$set(null); }
    collapse(node, offset) { this.setBaseAndExtent(node, offset || 0, node, offset || 0); }
    collapseToStart() { if (this.$range) this.$range.collapse(true); }
    collapseToEnd() { if (this.$range) this.$range.collapse(false); }
    extend(node, offset) { if (this.$range) this.$range.setEnd(node, offset || 0); }
    selectAllChildren(node) { var range = new Range(); range.selectNodeContents(node); this.$set(range); }
    setBaseAndExtent(a, i, b, j) {
      if (!a) return this.removeAllRanges();
      var range = new Range(), back = comparePoints(a, i, b, j) > 0;
      range.setStart(back ? b : a, back ? j : i);
      range.setEnd(back ? a : b, back ? i : j);
      this.$set(range);
    }
    containsNode(node) { return !!this.$range && this.$range.intersectsNode(node); }
    deleteFromDocument() { if (this.$range) this.$range.deleteContents(); }
    toString() { return this.$range ? this.$range.toString() : ''; }
  }
  Selection.prototype.empty = Selection.prototype.removeAllRanges;
  var selection = make(Selection);
  selection.$range = null;

  // ---- observers ----
  // The host calls `$iron_settle` when scripts rest: what the page watches is
  // measured then, and only if something changed.
  var watchers = new Set(), seenAt = '';
  function margins(text) {
    var parts = words(text || '0px').map(function (part) { return [parseFloat(part) || 0, /%$/.test(part)]; });
    return [parts[0], parts[1] || parts[0], parts[2] || parts[0], parts[3] || parts[1] || parts[0]];
  }
  class IntersectionObserver {
    constructor(callback, options) {
      if (typeof callback !== 'function') throw new TypeError('the callback is not a function');
      options = options || {};
      this.root = options.root || null;
      this.rootMargin = options.rootMargin || '0px 0px 0px 0px';
      this.thresholds = [].concat(options.threshold === undefined ? 0 : options.threshold).sort(function (a, b) { return a - b; });
      this.$callback = callback; this.$targets = new Map(); this.$records = [];
      this.$margins = margins(this.rootMargin);
    }
    observe(target) {
      if (!(target instanceof Element)) throw new TypeError('the target is not an Element');
      if (!this.$targets.has(target)) this.$targets.set(target, -1);
      watchers.add(this);
      seenAt = '';
    }
    unobserve(target) { this.$targets.delete(target); }
    disconnect() { this.$targets.clear(); watchers.delete(this); }
    takeRecords() { return this.$records.splice(0); }
    $check() {
      var view = dom.view(), self = this, m = this.$margins;
      var around = this.root instanceof Element ? this.root.getBoundingClientRect() : new DOMRect(0, 0, view[0], view[1]);
      function margin(at, size) { return m[at][1] ? m[at][0] * size / 100 : m[at][0]; }
      var top = around.top - margin(0, around.height), bottom = around.bottom + margin(2, around.height);
      var left = around.left - margin(3, around.width), right = around.right + margin(1, around.width);
      this.$targets.forEach(function (before, target) {
        var there = target.isConnected && dom.rect.call(target), rect = there ? target.getBoundingClientRect() : new DOMRect();
        var x = Math.max(rect.left, left), y = Math.max(rect.top, top);
        var width = Math.min(rect.right, right) - x, height = Math.min(rect.bottom, bottom) - y;
        var inside = !!there && width >= 0 && height >= 0, area = rect.width * rect.height;
        var ratio = !inside ? 0 : area ? width * height / area : 1;
        // Which threshold it is past: 0 is none.
        var now = inside ? 1 + self.thresholds.filter(function (t) { return ratio >= t; }).length : 0;
        if (now === before) return;
        self.$targets.set(target, now);
        self.$records.push({ target: target, time: performance.now(), rootBounds: around, boundingClientRect: rect,
          intersectionRatio: ratio, isIntersecting: inside,
          intersectionRect: inside ? new DOMRect(x, y, width, height) : new DOMRect() });
      });
    }
  }
  class ResizeObserver {
    constructor(callback) {
      if (typeof callback !== 'function') throw new TypeError('the callback is not a function');
      this.$callback = callback; this.$targets = new Map(); this.$records = [];
    }
    observe(target) {
      if (!(target instanceof Element)) throw new TypeError('the target is not an Element');
      this.$targets.set(target, '');
      watchers.add(this);
      seenAt = '';
    }
    unobserve(target) { this.$targets.delete(target); }
    disconnect() { this.$targets.clear(); watchers.delete(this); }
    $check() {
      var self = this;
      this.$targets.forEach(function (before, target) {
        var b = box(target), now = b[2] + 'x' + b[3];
        if (now === before) return;
        self.$targets.set(target, now);
        function pad(side) { return parseFloat(dom.computed.call(target, 'padding-' + side)) || 0; }
        var left = pad('left'), top = pad('top');
        var width = Math.max(0, b[6] - left - pad('right')), height = Math.max(0, b[7] - top - pad('bottom'));
        self.$records.push({ target: target, contentRect: new DOMRect(left, top, width, height),
          borderBoxSize: [{ inlineSize: b[2], blockSize: b[3] }], contentBoxSize: [{ inlineSize: width, blockSize: height }],
          devicePixelContentBoxSize: [{ inlineSize: width, blockSize: height }] });
      });
    }
  }
  w.$iron_settle = function () {
    if (!watchers.size) return false;
    var at = [dom.version()].concat(dom.view()).join();
    if (at === seenAt) return false;
    seenAt = at;
    var ran = false;
    Array.from(watchers).forEach(function (watcher) {
      watcher.$check();
      var records = watcher.$records.splice(0);
      if (!records.length) return;
      ran = true;
      try { watcher.$callback.call(watcher, records, watcher); } catch (error) { report(error, 'observer'); }
      dom.flush();
    });
    return ran;
  };

  class MutationRecord { constructor() { illegal(); } }
  var mutationObservers = new Set();
  class MutationObserver {
    constructor(callback) {
      if (typeof callback !== 'function') throw new TypeError('the callback is not a function');
      this.$callback = callback; this.$targets = new Map(); this.$records = []; this.$queued = false;
    }
    observe(target, options) {
      options = Object.assign({}, options);
      if (options.attributes === undefined && (options.attributeOldValue || options.attributeFilter)) options.attributes = true;
      if (options.characterData === undefined && options.characterDataOldValue) options.characterData = true;
      if (!(target instanceof Node)) throw new TypeError('the target is not a Node');
      if (!options.childList && !options.attributes && !options.characterData) throw new TypeError('nothing to observe');
      this.$targets.set(target, options);
      mutationObservers.add(this);
      w.$iron_mutate = mutated;
    }
    disconnect() { this.$targets.clear(); this.$records = []; mutationObservers.delete(this); }
    takeRecords() { return this.$records.splice(0); }
  }
  function mutated(type, node, added, removed, name, old) {
    mutationObservers.forEach(function (observer) {
      var wanted = false, keep = false;
      observer.$targets.forEach(function (options, target) {
        if (!options[type] || (type === 'attributes' && options.attributeFilter && options.attributeFilter.indexOf(name) < 0)) return;
        if (target !== node && !(options.subtree && dom.contains.call(target, node))) return;
        wanted = true;
        keep = keep || !!options[type === 'attributes' ? 'attributeOldValue' : 'characterDataOldValue'];
      });
      if (!wanted) return;
      observer.$records.push(Object.assign(make(MutationRecord), { type: type, target: node,
        addedNodes: fixed(added), removedNodes: fixed(removed), attributeName: name, attributeNamespace: null,
        oldValue: keep ? old : null,
        previousSibling: added.length ? added[0].previousSibling : null,
        nextSibling: added.length ? added[added.length - 1].nextSibling : null }));
      if (observer.$queued) return;
      observer.$queued = true;
      Promise.resolve().then(function () {
        observer.$queued = false;
        var records = observer.takeRecords();
        if (!records.length) return;
        try { observer.$callback.call(observer, records, observer); } catch (error) { report(error, 'MutationObserver'); }
      });
    });
  }

  class MediaQueryList extends EventTarget {
    constructor(query) { super(); this.media = String(query); this.onchange = null; this.$was = this.matches; queries.push(this); }
    get matches() { return dom.media(this.media); }
    addListener(f) { this.addEventListener('change', f); }
    removeListener(f) { this.removeEventListener('change', f); }
  }
  var queries = [];
  // The window has another size or was scrolled; the host has already said so.
  w.$iron_view = function (resized) {
    if (!resized) return dispatch(document, new Event('scroll', { bubbles: true }), true);
    dispatch(w, new Event('resize'), true);
    queries.forEach(function (query) {
      if (query.matches === query.$was) return;
      query.$was = query.matches;
      dispatch(query, new w.MediaQueryListEvent('change', { media: query.media, matches: query.matches }), true);
    });
  };

  // ---- storage ----
  // shortcut: lives as long as the page; keep it by origin when there is a place.
  class Storage {
    constructor() { illegal(); }
    get length() { return this.$data.size; }
    key(index) { var key = Array.from(this.$data.keys())[index]; return key === undefined ? null : key; }
    getItem(key) { key = String(key); return this.$data.has(key) ? this.$data.get(key) : null; }
    setItem(key, value) {
      if (arguments.length < 2) throw new TypeError('2 arguments required');
      put(this.$data, String(key), String(value));
    }
    removeItem(key) { this.$data.delete(String(key)); }
    clear() { this.$data.clear(); }
  }
  // Five million code units an area, as other browsers allow about.
  function put(data, key, value) {
    var size = key.length + value.length;
    data.forEach(function (v, k) { if (k !== key) size += k.length + v.length; });
    if (size > 5242880) throw domError('QuotaExceededError', 'the storage area is full');
    data.set(key, value);
  }
  function storage() {
    var target = make(Storage), data = new Map();
    hidden(target, '$data', data);
    return new Proxy(target, {
      get: function (_, key) {
        if (typeof key !== 'string' || key in target) {
          var value = target[key];
          return typeof value === 'function' ? value.bind(target) : value;
        }
        return data.get(key);
      },
      set: function (_, key, value) { put(data, String(key), String(value)); return true; },
      has: function (_, key) { return key in target || data.has(key); },
      deleteProperty: function (_, key) { data.delete(key); return true; },
      ownKeys: function () { return Array.from(data.keys()); },
      getOwnPropertyDescriptor: function (_, key) {
        return data.has(key) ? { value: data.get(key), writable: true, enumerable: true, configurable: true } : undefined;
      }
    });
  }

  // ---- files ----
  class FileReader extends EventTarget {
    constructor() {
      super();
      this.readyState = 0; this.result = null; this.error = null;
      this.onload = this.onloadstart = this.onloadend = this.onerror = this.onprogress = this.onabort = null;
    }
    $read(promise) {
      var self = this;
      if (this.readyState === 1) throw domError('InvalidStateError');
      this.readyState = 1;
      promise.then(function (result) {
        later(function () {
          if (self.readyState !== 1) return;
          self.readyState = 2;
          self.result = result;
          ['load', 'loadend'].forEach(function (type) { dispatch(self, new w.ProgressEvent(type)); });
        });
      });
    }
    readAsText(blob) { this.$read(blob.text()); }
    readAsArrayBuffer(blob) { this.$read(blob.arrayBuffer()); }
    readAsBinaryString(blob) { this.$read(Promise.resolve(w.$iron_binary(blob))); }
    readAsDataURL(blob) {
      this.$read(Promise.resolve('data:' + (blob.type || 'application/octet-stream') + ';base64,' + w.btoa(w.$iron_binary(blob))));
    }
    abort() { if (this.readyState === 1) { this.readyState = 2; dispatch(this, new w.ProgressEvent('abort')); } }
  }

  // ---- the window ----
  class Navigator { constructor() { illegal(); } }
  function refuse(name) { return function () { return Promise.reject(domError(name || 'NotAllowedError', 'not available')); }; }
  mix(Navigator, {
    get userAgent() { return w.$iron_agent; },
    get appVersion() { return w.$iron_agent.replace(/^Mozilla\//, ''); },
    get appName() { return 'Netscape'; }, get appCodeName() { return 'Mozilla'; }, get product() { return 'Gecko'; },
    get platform() { return 'Linux x86_64'; }, get vendor() { return ''; }, get vendorSub() { return ''; },
    get productSub() { return '20030107'; },
    get language() { return 'es-ES'; }, get languages() { return ['es-ES', 'es', 'en']; },
    get onLine() { return true; }, get cookieEnabled() { return true; }, get doNotTrack() { return null; },
    get hardwareConcurrency() { return 4; }, get deviceMemory() { return 4; }, get maxTouchPoints() { return 0; },
    get webdriver() { return false; }, get pdfViewerEnabled() { return false; },
    get plugins() { return fixed([]); }, get mimeTypes() { return fixed([]); },
    javaEnabled: function () { return false; },
    sendBeacon: function sendBeacon(url, data) {
      w.fetch(url, { method: 'POST', body: data === undefined ? null : data }).catch(function () {});
      return true;
    },
    vibrate: function () { return false; }
  });
  var navigator = make(Navigator);
  navigator.clipboard = { writeText: refuse(), readText: refuse(), write: refuse(), read: refuse() };
  navigator.permissions = { query: function (what) {
    return Promise.resolve(Object.assign(Object.create(EventTarget.prototype), { name: what && what.name, state: 'denied', onchange: null }));
  } };
  // Only what is true is claimed: decoding is in software.
  navigator.mediaCapabilities = {
    decodingInfo: function (config) {
      var tracks = [config && config.video, config && config.audio].filter(Boolean);
      if (!tracks.length) return Promise.reject(new TypeError('no audio or video configuration'));
      var supported = tracks.every(function (t) { return w.MediaSource.isTypeSupported(t.contentType); });
      return Promise.resolve({ supported: supported, smooth: supported, powerEfficient: false, configuration: config });
    }
  };
  // Kept for the page; this browser has no media controls outside it.
  var actions = {};
  navigator.mediaSession = { metadata: null, playbackState: 'none',
    setActionHandler: function (name, handler) { actions[name] = handler; }, setPositionState: function () {},
    setCameraActive: function () {}, setMicrophoneActive: function () {} };
  w.MediaMetadata = function MediaMetadata(init) {
    var from = init || {};
    this.title = String(from.title || ''); this.artist = String(from.artist || ''); this.album = String(from.album || '');
    this.artwork = Array.from(from.artwork || []);
  };
  // shortcut: `require-trusted-types-for` is not enforced, so a policy only
  // wraps what its rules return.
  class Trusted {
    constructor(value) { this.$value = value; }
    toString() { return this.$value; }
    toJSON() { return this.$value; }
  }
  class TrustedHTML extends Trusted {}
  class TrustedScript extends Trusted {}
  class TrustedScriptURL extends Trusted {}
  var defaultPolicy = null;
  w.trustedTypes = {
    createPolicy: function (name, rules) {
      var policy = { name: String(name) };
      [['createHTML', TrustedHTML], ['createScript', TrustedScript], ['createScriptURL', TrustedScriptURL]].forEach(function (pair) {
        policy[pair[0]] = function (input) {
          var rule = rules && rules[pair[0]];
          if (!rule) throw new TypeError('The policy ' + name + ' has no ' + pair[0] + '.');
          return new pair[1](String(rule.apply(null, [String(input)].concat([].slice.call(arguments, 1)))));
        };
      });
      if (policy.name === 'default') defaultPolicy = policy;
      return policy;
    },
    isHTML: function (v) { return v instanceof TrustedHTML; },
    isScript: function (v) { return v instanceof TrustedScript; },
    isScriptURL: function (v) { return v instanceof TrustedScriptURL; },
    emptyHTML: new TrustedHTML(''),
    emptyScript: new TrustedScript(''),
    get defaultPolicy() { return defaultPolicy; },
    getAttributeType: function () { return null; },
    getPropertyType: function () { return null; }
  };
  w.TrustedHTML = TrustedHTML; w.TrustedScript = TrustedScript; w.TrustedScriptURL = TrustedScriptURL;
  navigator.storage = { estimate: function () { return Promise.resolve({ quota: 0, usage: 0 }); },
    persist: function () { return Promise.resolve(false); }, persisted: function () { return Promise.resolve(false); } };
  navigator.geolocation = {
    getCurrentPosition: function (_, failed) { if (failed) later(function () { failed({ code: 1, message: 'denied' }); }); },
    watchPosition: function (_, failed) { this.getCurrentPosition(_, failed); return 0; },
    clearWatch: function () {}
  };
  // One holder at a time by name, within the page.
  var locks = {};
  navigator.locks = {
    request: function (name, options, callback) {
      callback = callback || options;
      var turn = (locks[name] || Promise.resolve()).then(function () { return callback({ name: name, mode: 'exclusive' }); });
      locks[name] = turn.catch(function () {});
      return turn;
    },
    query: function () { return Promise.resolve({ held: [], pending: [] }); }
  };

  class Window extends EventTarget { constructor() { super(); illegal(); } }
  document = dom.node(0);
  prototypes['#document'] = HTMLDocument.prototype;
  prototypes['#text'] = Text.prototype;
  prototypes['#comment'] = Comment.prototype;
  prototypes['#doctype'] = DocumentType.prototype;
  prototypes['#fragment'] = DocumentFragment.prototype;
  prototypes['#shadow-root'] = ShadowRoot.prototype;
  w.$iron_classes = prototypes;
  Object.setPrototypeOf(document, HTMLDocument.prototype);

  // Elements with an id or a name are also `window.thatId`, and forms and
  // their controls `document.thatName` and `form.thatName`.
  function naming(Class) {
    var names = Object.create(Object.getPrototypeOf(Class.prototype));
    Object.setPrototypeOf(Class.prototype, names);
    return names;
  }
  var windowNames = naming(Window), documentNames = naming(HTMLDocument), formNames = naming(HTMLFormElement), namedAt = -1;
  function name(names, key, find) {
    if (!key || key in names) return;
    Object.defineProperty(names, key, { configurable: true, enumerable: false,
      get: function () { return find.call(this, key) || undefined; },
      set: function (value) { Object.defineProperty(this, key, { value: value, writable: true, enumerable: true, configurable: true }); } });
  }
  function byId(key) { return dom.getElementById.call(document, key) || dom.byAttribute.call(document, 'name', key)[0]; }
  function byDocumentName(key) { return dom.byAttribute.call(document, 'name', key)[0]; }
  function byControl(key) { return this instanceof HTMLFormElement ? this.elements.namedItem(key) : null; }
  w.$iron_names = function () {
    var version = dom.version();
    if (version === namedAt) return;
    namedAt = version;
    dom.byAttribute.call(document, 'id').forEach(function (element) {
      var id = getAttr.call(element, 'id');
      if (!(id in w)) name(windowNames, id, byId);
      if (/^(input|select|textarea|button)$/.test(dom.tag.call(element)) && !(id in HTMLFormElement.prototype)) name(formNames, id, byControl);
    });
    dom.byAttribute.call(document, 'name').forEach(function (element) {
      var key = getAttr.call(element, 'name'), tag = dom.tag.call(element);
      if (/^(form|img|iframe|embed|object)$/.test(tag)) {
        if (!(key in w)) name(windowNames, key, byId);
        if (!(key in document)) name(documentNames, key, byDocumentName);
      } else if (/^(input|select|textarea|button|fieldset|output)$/.test(tag) && !(key in HTMLFormElement.prototype)) name(formNames, key, byControl);
    });
  };

  Object.assign(classes, { Node: Node, NodeList: NodeList, HTMLCollection: HTMLCollection, HTMLAllCollection: HTMLAllCollection, NamedNodeMap: NamedNodeMap,
    CharacterData: CharacterData, Text: Text, Comment: Comment, CDATASection: CDATASection, ProcessingInstruction: ProcessingInstruction, DocumentType: DocumentType, Attr: Attr,
    DOMTokenList: DOMTokenList, DOMStringMap: DOMStringMap, CSSStyleDeclaration: CSSStyleDeclaration, CSSRule: CSSRule,
    CSSStyleRule: CSSRule, CSSStyleSheet: CSSStyleSheet, StyleSheet: CSSStyleSheet, DOMRect: DOMRect,
    DOMRectReadOnly: DOMRectReadOnly, DOMPoint: DOMPoint, Element: Element, Animation: Animation, HTMLElement: HTMLElement,
    CustomElementRegistry: CustomElementRegistry, DocumentFragment: DocumentFragment, ShadowRoot: ShadowRoot,
    FileList: FileList, HTMLOptionsCollection: HTMLOptionsCollection, RadioNodeList: RadioNodeList,
    HTMLFormControlsCollection: HTMLFormControlsCollection, TextTrack: TextTrack, SVGElement: SVGElement, SVGAnimatedString: SVGAnimatedString, SVGGraphicsElement: SVGGraphicsElement,
    MathMLElement: MathMLElement, SVGSVGElement: SVGSVGElement, SVGGeometryElement: SVGGeometryElement, SVGPathElement: SVGPathElement,
    Location: Location, History: History, Document: Document, HTMLDocument: HTMLDocument, XMLDocument: XMLDocument,
    DOMParser: DOMParser, XMLSerializer: XMLSerializer, FontFace: FontFace, NodeFilter: NodeFilter, TreeWalker: TreeWalker,
    NodeIterator: NodeIterator, Range: Range, Selection: Selection, IntersectionObserver: IntersectionObserver,
    ResizeObserver: ResizeObserver, MutationObserver: MutationObserver, MutationRecord: MutationRecord,
    MediaQueryList: MediaQueryList, Storage: Storage, FileReader: FileReader, Navigator: Navigator, Window: Window });
  Object.keys(classes).forEach(function (name) { publish(name, classes[name]); });
  Object.keys(svgInterfaces).forEach(function (name) { publish(name, svgInterfaces[name]); });

  class Screen {}
  mix(Screen, { get width() { return dom.view()[0]; }, get height() { return dom.view()[1]; },
    get availWidth() { return dom.view()[0]; }, get availHeight() { return dom.view()[1]; },
    colorDepth: 24, pixelDepth: 24, availLeft: 0, availTop: 0 });
  var screen = new Screen();
  screen.orientation = Object.assign(Object.create(EventTarget.prototype), { type: 'landscape-primary', angle: 0 });
  publish('Screen', Screen);

  Object.setPrototypeOf(w, Window.prototype);
  function windowGetter(name, get, set) {
    Object.defineProperty(w, name, { get: get, set: set || function (value) {
      Object.defineProperty(w, name, { value: value, writable: true, enumerable: true, configurable: true });
    }, enumerable: true, configurable: true });
  }
  windowGetter('innerWidth', function () { return dom.view()[0]; });
  windowGetter('innerHeight', function () { return dom.view()[1]; });
  windowGetter('outerWidth', function () { return dom.view()[0]; });
  windowGetter('outerHeight', function () { return dom.view()[1]; });
  windowGetter('scrollY', scrollTop);
  windowGetter('pageYOffset', scrollTop);
  windowGetter('origin', function () { return here.origin; });
  windowGetter('location', function () { return location; }, navigate);
  windowGetter('isSecureContext', function () { return here.protocol === 'https:' || /^(localhost|127\.0\.0\.1)$/.test(here.hostname); });
  var visualViewport = Object.assign(Object.create(EventTarget.prototype), { scale: 1, offsetLeft: 0, offsetTop: 0, pageLeft: 0 });
  Object.defineProperties(visualViewport, { width: { get: function () { return dom.view()[0]; } },
    height: { get: function () { return dom.view()[1]; } }, pageTop: { get: scrollTop } });
  function scrollTo(x, y) {
    y = typeof x === 'object' && x ? x.top : y;
    if (y !== undefined) scrollPage(y);
  }
  Object.assign(w, {
    document: document, navigator: navigator, clientInformation: navigator, history: make(History), screen: screen,
    parent: w, top: w, frames: w, length: 0, opener: null, frameElement: null, closed: false, name: '', status: '',
    external: {}, devicePixelRatio: 1, scrollX: 0, pageXOffset: 0, screenX: 0, screenY: 0, screenLeft: 0, screenTop: 0,
    crossOriginIsolated: false, event: undefined, visualViewport: visualViewport,
    localStorage: storage(), sessionStorage: storage(), customElements: new CustomElementRegistry(),
    getComputedStyle: getComputedStyle, getSelection: function getSelection() { return selection; },
    matchMedia: function matchMedia(query) { return new MediaQueryList(query); },
    scrollTo: scrollTo, scroll: scrollTo,
    scrollBy: function scrollBy(x, y) { scrollPage(scrollTop() + (Number(typeof x === 'object' && x ? x.top : y) || 0)); },
    // shortcut: no dialogs yet: what was said goes to the console.
    alert: function alert(message) { console.log('alert: ' + (message === undefined ? '' : message)); },
    confirm: function confirm() { return false; },
    prompt: function prompt() { return null; },
    // One window: what would open another goes in this one.
    open: function open(url) { if (url) navigate(url); return null; },
    close: function close() {}, stop: function stop() {}, print: function print() {},
    focus: function focus() {}, blur: function blur() {}, moveTo: function moveTo() {}, resizeTo: function resizeTo() {},
    postMessage: function postMessage(data, target) {
      var origin = typeof target === 'object' && target ? target.targetOrigin : target;
      if (origin && origin !== '*' && origin !== '/' && new URL(origin).origin !== here.origin) return;
      var copy = structuredClone(data);
      later(function () { dispatch(w, new w.MessageEvent('message', { data: copy, origin: here.origin, source: w })); });
    },
    reportError: function reportError(error) { report(error); },
    CSS: {
      supports: function (property, value) {
        if (value !== undefined) return property.slice(0, 2) === '--' || property in CSSStyleDeclaration.prototype;
        var selector = /^\s*selector\((.*)\)\s*$/.exec(property);
        if (selector) return dom.supports(selector[1]);
        var one = /^\s*\(?\s*([\w-]+)\s*:[^()]*(\([^()]*\))?[^()]*\)?\s*$/.exec(property);
        return !!one && (one[1].slice(0, 2) === '--' || one[1] in CSSStyleDeclaration.prototype);
      },
      escape: function (text) {
        return String(text).replace(/[\0-\x1f\x7f]|^-?\d|^-$|[^\x80-\uffff\w-]/g, function (c, at) {
          if (c === '\0') return '\ufffd';
          if (/[\x01-\x1f\x7f]/.test(c)) return '\\' + c.charCodeAt(0).toString(16) + ' ';
          if (/\d$/.test(c) && at === 0) return c.slice(0, -1) + '\\' + c.slice(-1).charCodeAt(0).toString(16) + ' ';
          return '\\' + c;
        });
      }
    }
  });
  HANDLERS.concat(WINDOW_HANDLERS).forEach(function (type) { w['on' + type] = null; });

  // ---- what the host fires ----
  var readyState = 'loading';
  function advance(state) {
    if (readyState === state) return;
    readyState = state;
    dispatch(document, new Event('readystatechange'), true);
  }
  // The end of the load: parsed, deferred scripts run, everything there.
  w.$iron_ready = function (step) {
    currentScript = null;
    if (step === 0) return advance('interactive');
    if (step === 1) {
      dispatch(document, new Event('DOMContentLoaded', { bubbles: true }), true);
      w.$iron_media_scan();
      // Pictures someone may look at are brought before the window's `load`:
      // those with a listener, and all of them on a page with a canvas.
      var draws = !!dom.query.call(document, 'canvas', true);
      dom.query.call(document, 'img[src],img[srcset]', false).forEach(function (element) {
        if (!element.$fetched && (draws || element.$ears || hasAttr.call(element, 'onload'))) fetchPicture(element);
      });
      return;
    }
    advance('complete');
    dom.query.call(document, 'img,iframe,link[rel~=stylesheet]', false).forEach(function (element) {
      // A picture hears `load` when it arrives.
      if (dom.tag.call(element) === 'img') return;
      element.$loading = false;
      if (element.$ears || hasAttr.call(element, 'onload')) dispatch(element, new Event('load'), true);
    });
    var body = document.body;
    HANDLERS.concat(WINDOW_HANDLERS).forEach(function (type) {
      if (body && hasAttr.call(body, 'on' + type) && !w['on' + type] &&
          (type === 'load' || type === 'resize' || type === 'scroll' || WINDOW_HANDLERS.indexOf(type) >= 0)) {
        w['on' + type] = compile(body, 'on' + type);
      }
    });
    dispatch(w, new Event('load'), true);
    dispatch(w, new w.PageTransitionEvent('pageshow'), true);
    var anchor = here.hash && document.getElementById(decodeURIComponent(here.hash.slice(1)));
    if (anchor) anchor.scrollIntoView();
  };
  function keyOf(key) {
    var codes = { Enter: 13, Tab: 9, Escape: 27, Backspace: 8, Delete: 46, ArrowLeft: 37, ArrowUp: 38, ArrowRight: 39,
      ArrowDown: 40, ' ': 32, Home: 36, End: 35, PageUp: 33, PageDown: 34 };
    var code = codes[key] || (key.length === 1 ? key.toUpperCase().charCodeAt(0) : 0);
    var name = key === ' ' ? 'Space' : /^[a-z]$/i.test(key) ? 'Key' + key.toUpperCase() : /^\d$/.test(key) ? 'Digit' + key : key;
    return { key: key, code: name, keyCode: code, which: code };
  }
  function trusted(target, event) {
    event.isTrusted = true;
    if (event.type === 'keydown' && event.key === 'Escape') {
      var go = dispatch(target, event, true);
      if (go) escaped();
      return go;
    }
    return target === document || !(target instanceof Element) || event.type !== 'click'
      ? dispatch(target, event, true) : clicked(target, event, true);
  }
  // Fires what the user did; whether the browser should go on as usual.
  w.$iron_fire = function (target, type, key) {
    if (type === 'focus') { moveFocus(target, true); return true; }
    if (type === 'blur') { if (focused === target) moveFocus(null, true); return true; }
    if (type === 'scroll') return dispatch(target, new Event('scroll'), true);
    var init = { bubbles: true, cancelable: true, composed: true, view: w };
    if (type === 'click') {
      var rect = target.getBoundingClientRect ? target.getBoundingClientRect() : new DOMRect();
      Object.assign(init, { clientX: Math.round(rect.x + rect.width / 2), clientY: Math.round(rect.y + rect.height / 2),
        detail: 1, pointerId: 1, pointerType: 'mouse', isPrimary: true });
      init.screenX = init.clientX; init.screenY = init.clientY;
      [['pointerdown', 1], ['mousedown', 1], ['pointerup', 0], ['mouseup', 0]].forEach(function (step) {
        var Class = step[0].charAt(0) === 'p' ? w.PointerEvent : w.MouseEvent;
        trusted(target, new Class(step[0], Object.assign({}, init, { buttons: step[1] })));
      });
      return trusted(target, new w.PointerEvent('click', init));
    }
    if (/^key/.test(type)) return trusted(target, new w.KeyboardEvent(type, Object.assign(init, keyOf(key))));
    if (type === 'input') {
      return trusted(target, new w.InputEvent(type, { bubbles: true, composed: true, data: key || null,
        inputType: key ? 'insertText' : 'deleteContentBackward' }));
    }
    if (type === 'submit') {
      var form = target instanceof HTMLFormElement ? target : target.form || target;
      return trusted(form, new w.SubmitEvent(type, { bubbles: true, cancelable: true, submitter: form === target ? null : target }));
    }
    return trusted(target, new Event(type, { bubbles: type !== 'load', cancelable: type !== 'change' }));
  };
})(window);
