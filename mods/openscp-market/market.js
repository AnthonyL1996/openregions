// OpenSCP market window: the world market's prices inside the city.
//
// The game loads this file as an add-on script (see README.md). It adds one
// round icon to the game's row at the top right and one window, and only reads:
// it asks the server for the price history the game's depot window asks for too.
//
// The icon and the window are made of the game's own controls, styles and
// pictures, all used by name. If the game cannot make them, the same
// description is drawn with plain elements.
//
// Written for the game's 2011 WebKit: plain ES5, ASCII only, no style sheet.
(function () {
  'use strict';

  var ID = 'openscp-market';
  var HOUR = 3600000;
  var DAY = 24 * HOUR;
  var BLUE = 'rgb(38,94,148)', GREY = 'rgb(80,80,80)', LINE = 'rgb(210,210,210)';
  var UP = '#e2600a', DOWN = '#1a7fc0';
  var FACE = 'font-family:EAAGSimCityStdBk,Arial,Helvetica,sans-serif;';
  var MEDAL = 276712426;                 // the row's leftmost icon, ours goes beside it
  var OPTIONS = 185362957;               // the game's OPTIONS window
  var W = 640, H = 355;                  // our window
  var CW = 340, CH = 212;                // the chart in it

  // Numbers of our controls. The game sends every click to all its windows by
  // number, so these must be ours alone.
  var N = 0x5c0a0100, ICON = N + 1, CLOSE = N + 2, NOTE = N + 3, MAIN = N + 4, WORDS = N + 5, NAME = N + 6,
    PRICE = N + 7, CHART = N + 8, HIGH = N + 9, LOW = N + 10, NORMAL = N + 11, RANGE = N + 16, ROW = N + 32;

  // Resource id, name, the game's own price per truckload.
  // Goods made from one another stand together.
  var GOODS = [
    [0xbf75dc04, 'Crude oil', 9000],
    [0x9ea37dd1, 'Fuel', 36750],
    [0x27638c5b, 'Plastic', 21000],
    [0xcec5890c, 'Coal', 6000],
    [0x96cf3b07, 'Raw ore', 7500],
    [0x9375c65e, 'Metal', 31500],
    [0x1e16cfe6, 'Alloy', 42000],
    [0xbee1c73e, 'Processors', 100500],
    [0x8da94c6a, 'Computers', 184375],
    [0xb8b5dd59, 'TVs', 158125]
  ];
  // Name, length, hours in one candle.
  var RANGES = [['1D', DAY, 1], ['3D', 3 * DAY, 3], ['7D', 7 * DAY, 6]];
  var DAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
  var MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];

  // The words of ../words.json, put here by ../words.py: only languages that a
  // native speaker has read. English is what the script says by itself.
  var TALK = {};

  // A text in the language of the game, with its holes filled.
  function say(text, holes) {
    var code = '', list, name;
    try { code = String(window.scrui.gUIManager.mLocaleManager.mLocaleCode).toLowerCase(); } catch (e) { /* English */ }
    list = TALK[code.slice(0, 2)];
    if (list && Object.prototype.hasOwnProperty.call(list, text)) { text = list[text]; }
    for (name in holes || {}) { text = text.split('{' + name + '}').join(holes[name]); }
    return text;
  }

  // ---- reading the prices -------------------------------------------------

  // The answer as {id: [[ms, price], ...]}, oldest first whatever order it came in.
  function parse(text) {
    var out = {}, body = JSON.parse(text), rows = body && body.marketResourcePrices, i, j;
    if (!rows || typeof rows.length !== 'number') { throw new Error('no prices in the answer'); }
    for (i = 0; i < rows.length; i++) {
      var row = rows[i], list = row && row.pricing, points = [], clean = [];
      if (!list || typeof list.length !== 'number') { continue; }
      for (j = 0; j < list.length; j++) {
        var t = list[j] && list[j].priceSet, p = list[j] && list[j].buyPrice;
        if (typeof t === 'number' && isFinite(t) && typeof p === 'number' && isFinite(p) && p > 0) {
          points.push([t, p]);
        }
      }
      points.sort(function (a, b) { return a[0] - b[0]; });
      for (j = 0; j < points.length; j++) {
        if (!j || points[j][0] !== points[j - 1][0]) { clean.push(points[j]); }
      }
      out[parseInt(row.guid, typeof row.guid === 'string' ? 16 : 10)] = clean;
    }
    return out;
  }

  // The price that held at a time: the last one set at or before it.
  function priceAt(h, t) {
    var i, p = null;
    for (i = 0; i < h.length && h[i][0] <= t; i++) { p = h[i][1]; }
    return p;
  }

  // The points of the last `span` ms, with the price that held at its start.
  function since(h, span) {
    var from = h[h.length - 1][0] - span, out = [], i;
    for (i = 0; i < h.length; i++) { if (h[i][0] >= from) { out.push(h[i]); } }
    var held = priceAt(h, from);
    if (held !== null && out[0][0] > from) { out.unshift([from, held]); }
    return out;
  }

  function lowHigh(h, span) {
    var part = since(h, span), lo = part[0][1], hi = lo, i;
    for (i = 1; i < part.length; i++) {
      lo = Math.min(lo, part[i][1]);
      hi = Math.max(hi, part[i][1]);
    }
    return { lo: lo, hi: hi };
  }

  // No move for three hours or more, or no hourly price before the newest.
  function stands(h) {
    var last = h.length - 1, i = last;
    if (last < 1) { return false; }
    if (h[last][0] - h[last - 1][0] > 1.5 * HOUR) { return true; }
    while (i > 0 && h[i - 1][1] === h[last][1]) { i--; }
    return h[last][0] - h[i][0] >= 3 * HOUR;
  }

  // What the window shows, from the stored answer and the clock. A good
  // without a price is null.
  function read(data, now) {
    var goods = [], still = true, newest = 0, i, j;
    for (i = 0; i < GOODS.length; i++) {
      var all = data[GOODS[i][0]] || [], h = [];
      for (j = 0; j < all.length; j++) { if (all[j][0] <= now) { h.push(all[j]); } }
      if (!h.length) { goods.push(null); continue; }
      var end = h[h.length - 1], day = priceAt(h, end[0] - DAY);
      goods.push({ h: h, now: end[1], d24: day === null ? null : end[1] / day - 1 });
      still = still && stands(h);
      newest = Math.max(newest, end[0]);
    }
    return { goods: goods, still: still && newest > 0, newest: newest };
  }

  // ---- text ---------------------------------------------------------------

  function number(v) { return String(Math.round(v)).replace(/\B(?=(\d{3})+$)/g, say(',')); }
  function money(v) { return '\u00a7' + number(v); }
  function change(v) { return v === null ? '-' : Math.abs(v * 100).toFixed(1).replace('.', say('.')) + '%'; }
  function two(n) { return (n < 10 ? '0' : '') + n; }
  function clock(ms) { var d = new Date(ms); return two(d.getHours()) + ':' + two(d.getMinutes()); }
  function date(ms) { var d = new Date(ms); return say('{d} {m}', { d: d.getDate(), m: say(MONTHS[d.getMonth()]) }); }

  // ---- plain elements, for the chart and the drawn version ----------------

  function box(parent, css, text) {
    var e = document.createElement('div');
    e.style.cssText = 'position:absolute;margin:0;padding:0;border:0;white-space:nowrap;' + css;
    if (text !== undefined) { e.textContent = text; }
    if (parent) { parent.appendChild(e); }
    return e;
  }
  function at(x, y, w, h) {
    return 'left:' + Math.round(x) + 'px;top:' + Math.round(y) + 'px;width:' + Math.max(0, Math.round(w)) +
      'px;height:' + Math.max(0, Math.round(h)) + 'px;';
  }
  function font(size, bold, color) {
    return FACE + 'font-size:' + size + 'px;font-weight:' + (bold ? 'bold' : 'normal') + ';color:' + color + ';';
  }
  function round(r) { return '-webkit-border-radius:' + r + 'px;border-radius:' + r + 'px;'; }
  function shadow(s) { return '-webkit-box-shadow:' + s + ';box-shadow:' + s + ';'; }
  function empty(e) { while (e.firstChild) { e.removeChild(e.firstChild); } }

  // Nothing here may disturb the game: a fault takes all of it away for good.
  function guard(run) {
    try {
      return run();
    } catch (e) {
      try { quit(); } catch (e2) { /* nothing left to do */ }
      return undefined;
    }
  }

  // Keep the mouse out of the city. The game's interface looks for `mControl`
  // on the element under the mouse; this one takes the calls and does nothing.
  function shield(e) {
    var pressed = false;
    function none() { }
    function stop(ev) {
      if (ev && ev.stopPropagation) { ev.stopPropagation(); }
      if (ev) { ev.cancelBubble = true; }
    }
    e.mControl = {
      mSelectable: true, mPrivate_IsDestroyed: false, mParentControl: null,
      ConvertAbsoluteToLocalSpace: function (x, y) { return [x, y]; },
      Private_OnMouseDown: none, Private_OnMouseUp: none, Private_OnMouseMove: none,
      Private_OnGainFocus: none, Private_OnLoseFocus: none
    };
    e.onmousedown = function (ev) { pressed = true; stop(ev); };
    // The end of a drag that began in the city still belongs to the city.
    e.onmouseup = function (ev) { if (pressed) { stop(ev); } pressed = false; };
    e.onclick = e.ondblclick = stop;
    e.oncontextmenu = e.onmousewheel = e.onselectstart = function (ev) {
      stop(ev);
      if (ev && ev.preventDefault) { ev.preventDefault(); }
      return false;
    };
  }

  // ---- description of the icon and the window, in the game's layout form ---

  var count = 0;
  function part(type, id, x, y, w, h, more) {
    var o = { type: type, instanceID: ++count, left: x, top: y, width: w, height: h, visibility: true }, k;
    if (id) { o.controlID = id; }
    for (k in more) { if (more.hasOwnProperty(k)) { o[k] = more[k]; } }
    return o;
  }
  function pictures(list) { return { type: 2, images: list }; }
  function styles(list) { return { type: 5, cssStyles: list }; }
  function label(id, x, y, w, h, style, color, text) {
    return part('cText', id, x, y, w, h, { ignoreMouse: true, textStyle: style, textColor: color, text: text || '', textWrap: false, textOverflowEllipsis: false });
  }
  // Kind 0 is a push button, 2 one of a group of which one is on.
  function button(id, x, y, w, h, kind, drawable, kids) {
    return part('cButton', id, x, y, w, h, { buttonType: kind, drawable: drawable, children: kids || [], audioMouseOn: 'play_rolloverd', audioMouseDown: 'play_clickd' });
  }
  function group(id, x, y, w, h, kids) { return part('cWindow', id, x, y, w, h, { children: kids }); }

  // The same build as the medal beside it: round button, dark picture, white
  // picture while the mouse is on it, gloss.
  function iconParts() {
    var face = 'Graphics/Common/Buttons/Button_Palette_Rounded_', sign = 'Graphics/Icons/DataLayerIcons/icn_HeavyLayer_ImportExport';
    function still(x, y, w, h, file, more) {
      var o = part('cWindow', 0, x, y, w, h, { ignoreMouse: true, drawable: pictures([file]) }), k;
      for (k in more) { if (more.hasOwnProperty(k)) { o[k] = more[k]; } }
      return o;
    }
    function turn(one, from, to) {
      return { animatedControlIID: one.instanceID, propertyTimelines: [{ propertyID: 'controlVisible', propertyDataType: 'boolean',
        keyFrames: [{ timeMS: 0, interpolationType: 0, value: from }, { timeMS: 33, interpolationType: 0, value: to }] }] };
    }
    var push = button(ICON, 0, 0, 30, 30, 0, pictures([face + 'Normal_sm.png', face + 'Highlighted_sm.png', face + 'Selected_sm.png', face + 'Disabled_sm.png']));
    var dark = still(4, 4, 22, 22, sign + '.png'), white = still(4, 4, 22, 22, sign + '_white.png', { visibility: false });
    var gloss = still(1, 2, 28, 20, 'Graphics/Common/Buttons/btn-tool-spec.png', { scale: 0.8, desiredOpacity: 0.6 });
    return part('cWindow', 0, -33, 0, 35, 35, { ignoreMouse: true, children: [push, dark, white, gloss],
      animations: [{ type: 'cAnimation', triggerObjectIID: push.instanceID, triggerType: 1, reverseTriggerObjectIID: -1, reverseTriggerType: 2,
        controlTimelines: [turn(dark, true, false), turn(white, false, true)] }] });
  }

  function windowParts(x, y) {
    var shut = 'Graphics/Common/Buttons/Button_Close_Window_', std = 'Graphics/Common/Buttons/Button_Standard_Short_';
    var on = 'FE_DropDownButtonEntry_Selected', entry = 'FE_DropDownButton_', rows = [], spans = [], i;
    for (i = 0; i < GOODS.length; i++) {
      rows.push(button(ROW + i * 8, 0, 21 + i * 28, 270, 28, 2,
        styles([entry + 'Normal', entry + 'Highlighted', entry + 'Down', entry + 'Disabled', on, on, on, entry + 'Disabled']), [
          label(ROW + i * 8 + 1, 9, 4, 100, 20, 'Head_14_Lt_Vmid', BLUE, say(GOODS[i][1])),
          label(ROW + i * 8 + 2, 100, 4, 80, 20, 'Head_14_Rt_Vmid', GREY),
          part('cWindow', ROW + i * 8 + 3, 194, 10, 11, 8, { ignoreMouse: true }),
          label(ROW + i * 8 + 4, 200, 4, 61, 20, 'Head_12_Rt_Vmid', GREY)]));
    }
    for (i = 0; i < RANGES.length; i++) {
      spans.push(button(RANGE + i * 2, i * 50, 0, 48, 24, 2,
        pictures([std + 'Normal.png', std + 'Highlighted.png', std + 'Selected.png', std + 'Disabled.png',
          std + 'Selected.png', std + 'SelectedHigh.png', std + 'Selected.png', std + 'Disabled.png']),
        [label(RANGE + i * 2 + 1, 0, 0, 48, 24, 'Head_11_CR_Vmid_UC', BLUE, say(RANGES[i][0]))]));
    }
    function figure(id, x, name) {
      return [label(0, x, 267, 108, 14, 'Body_12_CR_Vmid', GREY, name), label(id, x, 281, 108, 18, 'Head_14_Cr_Vmid', BLUE)];
    }
    return part('cWindow', N, x, y, W, H, { horizontalPinType: 3, verticalPinType: 3, zIndex: 3, children: [
      part('cWindow', 0, 0, 35, W, H - 35, { drawable: styles(['Panel_flatFill_Bottom']) }),
      part('cWindow', 0, 0, 0, W, 35, { drawable: styles(['FE_Header_BG']) }),
      label(0, 220, 5, 200, 26, 'Header_24_Center_Upper', BLUE, say('Market')),
      label(NOTE, 12, 8, 215, 20, 'Body_12_LT_Vmid', GREY),
      button(CLOSE, W - 31, 3, 28, 28, 0, pictures([shut + 'Normal2.png', shut + 'Highlight2.png', shut + 'Selected2.png', shut + 'Normal2.png'])),
      group(MAIN, 0, 42, W, H - 42, [
        group(0, 12, 0, 270, 301, [
          label(0, 9, 0, 100, 18, 'Head_11_LT_Vmid', GREY, say('Resource')),
          label(0, 100, 0, 80, 18, 'Head_11_RT_Vmid', GREY, say('Price')),
          label(0, 181, 0, 80, 18, 'Head_11_RT_Vmid', GREY, say('24h'))].concat(rows)),
        group(0, 290, 0, CW, 301, [
          label(NAME, 6, 0, 180, 18, 'Head_14_Lt_Vmid', BLUE),
          label(PRICE, 6, 18, 180, 24, 'Head_18_LT_Vmid', GREY),
          group(0, 192, 6, 148, 24, spans),
          part('cWindow', CHART, 0, 48, CW, CH)].concat(figure(HIGH, 8, say('High')), figure(LOW, 116, say('Low')), figure(NORMAL, 224, say('Normal'))))]),
      label(WORDS, 0, 178, W, 24, 'Head_18_CR_Vmid', GREY)] });
  }

  // ---- making it: the game's controls, or plain elements ------------------

  // Both answer the same calls. `parent` is a control of the game.
  function native(what, parent) {
    var top = null;
    try { top = window.scrui.cControlBase.Deserialize(what, parent); } catch (e) { top = null; }
    if (!top) { return null; }
    function find(id) {
      var c = top.mControlID === id ? top : top.FindControlByID(id);
      if (!c) { throw new Error('a control is missing'); }
      return c;
    }
    // Take a half-made one away at once, so that the drawn one can come instead.
    try { check(what, find); } catch (e2) { try { top.DestroyControl(); } catch (e3) { /* gone */ } return null; }
    return {
      text: function (id, s) { find(id).SetText(s); },
      color: function (id, c) { find(id).SetTextColor(c); },
      select: function (id, on) { find(id).SetSelected(on); },
      show: function (id, on) { find(id).SetVisibility(on); },
      tip: function (id, s) { find(id).SetTooltipText(s); },
      click: function (id, run) { find(id).RegisterEventCallback(window.scrui.kMsgTypeButtonClicked, function () { guard(run); }); },
      element: function (id) { return find(id).mRootElement; },
      alive: function () { return !top.mPrivate_IsDestroyed && !!top.mRootElement; },
      // Later, because a control must not go away inside its own click.
      remove: function () { window.setTimeout(function () { try { top.DestroyControl(); } catch (e4) { /* gone */ } }, 0); }
    };
  }

  function check(what, find) {
    var kids = what.children || [], i;
    if (what.controlID) { find(what.controlID); }
    for (i = 0; i < kids.length; i++) { check(kids[i], find); }
  }

  function drawn(what, parent) {
    var known = {}, top = null;
    function look(o, selected) {
      var d = o.drawable, first = d && (d.images || d.cssStyles)[0] || '';
      if (/^FE_Header/.test(first)) { return 'background:#dcdcdc;border-bottom:1px solid #aaa;-webkit-border-radius:12px 12px 0 0;border-radius:12px 12px 0 0;'; }
      if (/^Panel_/.test(first)) { return 'background:#ebebeb;-webkit-border-radius:0 0 12px 12px;border-radius:0 0 12px 12px;' + shadow('0 2px 5px #000'); }
      if (/^FE_DropDown/.test(first)) { return 'background:' + (selected ? '#0a8cff' : '#f0f0f0') + ';' + shadow('inset 0 0 0 1px #c8c8c8'); }
      if (/Button_Standard/.test(first)) { return 'background:' + (selected ? '#2ab4f5' : '#f4f4f4') + ';' + round(12) + shadow('0 1px 3px #555'); }
      if (/Button_(Close|Palette)/.test(first)) { return 'background:#f4f4f4;' + round(15) + shadow('0 1px 3px #555'); }
      return '';
    }
    // Size, side and capitals are in the names of the game's text styles.
    function words(o) {
      var s = o.textStyle, side = /Center|_CR_/i.test(s) ? 'center' : /Right|_RT_/i.test(s) ? 'right' : 'left';
      return font(parseInt(s.replace(/\D+/, ''), 10), !/^Body/.test(s), o.textColor) + 'text-align:' + side + ';line-height:' + o.height + 'px;' +
        (/_UC$|_Upper$/.test(s) ? 'text-transform:uppercase;' : '');
    }
    function make(o, into) {
      if (/\.png$/.test(o.drawable && o.drawable.images && o.drawable.images[0] || '') && o.type !== 'cButton') { return; }
      var css = at(o.left, o.top, o.width, o.height), kids = o.children || [], i;
      var e = box(into, css + look(o, false) + (o.type === 'cText' ? words(o) : '') + (o.type === 'cButton' ? 'cursor:pointer;' : ''), o.type === 'cText' ? o.text : undefined);
      if (o.controlID) { known[o.controlID] = { e: e, o: o }; }
      if (o.controlID === CLOSE) { box(e, at(0, 0, 28, 28) + font(16, true, '#c00') + 'line-height:28px;text-align:center;', '\u00d7'); }
      if (o.controlID === ICON) {
        for (i = 0; i < 3; i++) { box(e, at(8 + i * 5, [14, 8, 11][i], 4, [8, 9, 11][i]) + 'background:' + BLUE + ';'); }
      }
      for (i = 0; i < kids.length; i++) { make(kids[i], e); }
      return e;
    }
    top = make(what, parent);
    top.style.pointerEvents = 'auto';    // the medal's own box lets the mouse through
    top.id = ID + (known[N] ? '' : '-button');
    shield(top);
    return {
      text: function (id, s) { known[id].e.textContent = s; },
      color: function (id, c) { known[id].e.style.color = c; },
      select: function (id, on) { known[id].e.style.cssText = known[id].e.style.cssText.replace(/background[^;]*;/g, '') + look(known[id].o, on); },
      show: function (id, on) { known[id].e.style.display = on ? 'block' : 'none'; },
      tip: function (id, s) { known[id].e.title = s; },
      click: function (id, run) { known[id].e.onclick = function () { guard(run); }; },
      element: function (id) { return known[id].e; },
      alive: function () { return !!top.parentNode && (top.parentNode === document.body || document.body.contains(top)); },
      remove: function () { if (top.parentNode) { top.parentNode.removeChild(top); } }
    };
  }

  // ---- state --------------------------------------------------------------

  var icon = null, win = null, open = false, stopped = false, timer = null, keys = null;
  var data = null, view = null, fault = '', loading = false;
  var asked = 0, question = 0, shown = '', picked = 0, range = 2;

  function quit() {
    stopped = true;
    open = false;
    if (timer) { window.clearInterval(timer); }
    freeEscape();
    if (win) { win.remove(); }
    if (icon) { icon.remove(); }
    win = icon = null;
  }

  // ---- asking the server --------------------------------------------------

  function address() {
    var ids = [], i;
    for (i = 0; i < GOODS.length; i++) { ids.push('0x' + GOODS[i][0].toString(16)); }
    return window.scrui.GetRestPath() + 'market/truck/resource/' + ids.join(',') + '/history.json?numberOfDays=7&t=' +
      new Date().getTime();
  }

  // At most once a minute, and only when something new can be there.
  function ask() {
    var now = new Date().getTime(), wait = now - asked;
    if (loading || (asked && wait >= 0 && wait < 60000)) { return; }
    if (data && view && view.newest && !fault && now < view.newest + HOUR && wait >= 0 && wait < 300000) { return; }
    asked = now;
    // The depot window does not ask either in a single-player city.
    if (window.simcity.gGlobalUIHandler.mOfflineMode) {
      fault = say('City not online');
      return;
    }
    var mine = ++question, x = null, late;
    loading = true;
    function done(text, problem) {
      if (mine !== question || stopped) { return; }
      question++;
      window.clearTimeout(late);
      loading = false;
      fault = problem;
      if (!problem) {
        try { data = parse(text); } catch (e) { fault = say('Bad answer from the server'); }
      }
      guard(refresh);
    }
    late = window.setTimeout(function () {
      done('', say('Server offline'));
      try { x.abort(); } catch (e) { /* already gone */ }
    }, 15000);
    try {
      x = new XMLHttpRequest();
      x.open('GET', address(), true);
      x.onreadystatechange = function () {
        if (x.readyState !== 4) { return; }
        if (x.status === 200) {
          done(x.responseText, '');
        } else {
          done('', x.status ? say('Server refused ({n})', { n: x.status }) : say('Server offline'));
        }
      };
      x.send(null);
    } catch (e) {
      done('', say('Server offline'));
    }
  }

  // ---- chart --------------------------------------------------------------

  // Bars of `k` hours, newest last. A bar opens at the close of the one before.
  function bars(h, size, k) {
    var out = [], end = h[h.length - 1][0], stop = end - size, i;
    for (; end > stop && end > h[0][0]; end -= k * HOUR) {
      var from = end - k * HOUR, o = priceAt(h, from), b = null;
      if (o !== null) { b = { t: end, o: o, h: o, l: o, c: o }; }
      for (i = 0; i < h.length; i++) {
        if (h[i][0] <= from || h[i][0] > end) { continue; }
        var p = h[i][1];
        if (!b) { b = { t: end, o: p, h: p, l: p, c: p }; }
        b.h = Math.max(b.h, p);
        b.l = Math.min(b.l, p);
        b.c = p;
      }
      out.unshift(b);
    }
    return out;
  }

  function candles(area, h, normal, size, k) {
    var c = bars(h, size, k), i, lo = c[0].l, hi = c[0].h, L = 54, R = 10, T = 6, B = 20, pw = CW - L - R, ph = CH - T - B;
    for (i = 1; i < c.length; i++) { lo = Math.min(lo, c[i].l); hi = Math.max(hi, c[i].h); }
    var pad = Math.max((hi - lo) * 0.06, normal * 0.01);
    lo = Math.max(0, lo - pad);
    hi += pad;
    var slot = pw / c.length, bw = Math.max(3, Math.min(14, Math.round(slot * 0.66)));
    var t1 = c[c.length - 1].t, t0 = t1 - c.length * k * HOUR;
    function x(t) { return L + pw * (t - t0) / (t1 - t0); }
    function y(v) { return T + ph * (1 - (v - lo) / (hi - lo)); }

    box(area, at(L, T, pw, ph) + 'background:#fff;');
    var base = Math.pow(10, Math.floor(Math.log((hi - lo) / 5) / Math.LN10)), sizes = [1, 2, 2.5, 5, 10, 20], step = 0, v;
    for (i = 0; i < sizes.length && !step; i++) { if ((hi - lo) / (sizes[i] * base) <= 5.5) { step = sizes[i] * base; } }
    step = Math.max(1, step);
    for (v = Math.ceil(lo / step) * step; v <= hi; v += step) {
      box(area, at(L, y(v), pw, 1) + 'background:' + LINE + ';');
      box(area, at(0, y(v) - 7, L - 6, 14) + font(11, false, GREY) + 'line-height:14px;text-align:right;', number(v));
    }
    // Hours of a day, half days of three, midnights of a week.
    var long = t1 - t0, d = new Date(t0), every = long > 3.5 * DAY ? 24 : long > 1.5 * DAY ? 12 : long > 12 * HOUR ? 6 : long > 6 * HOUR ? 2 : 1;
    d.setMinutes(0, 0, 0);
    for (; d.getTime() <= t1; d.setTime(d.getTime() + HOUR)) {
      var t = d.getTime();
      if (t < t0 || d.getHours() % every || x(t) < L + 12 || x(t) > CW - 18) { continue; }
      box(area, at(x(t), T + ph, 1, 4) + 'background:' + GREY + ';');
      box(area, at(x(t) - 25, T + ph + 5, 50, 14) + font(11, false, GREY) + 'line-height:14px;text-align:center;', every > 6 && !d.getHours() ? date(t) : clock(t));
    }
    if (normal >= lo && normal <= hi) { box(area, at(L, y(normal), pw, 0) + 'border-top:1px dashed ' + GREY + ';'); }
    for (i = 0; i < c.length; i++) {
      var left = Math.round(L + slot * (i + 0.5) - bw / 2), color = 'background:' + (c[i].c >= c[i].o ? UP : DOWN) + ';';
      var top = y(Math.max(c[i].o, c[i].c)), low = y(Math.min(c[i].o, c[i].c));
      box(area, at(left + Math.floor(bw / 2) - (bw % 2 ? 0 : 1), y(c[i].h), bw % 2 ? 1 : 2, y(c[i].l) - y(c[i].h)) + color);
      box(area, at(left, top, bw, Math.max(2, low - top)) + color);
    }

    // The box beside the mouse, in the look of the game's tooltip.
    var rule = box(area, at(0, T, 1, ph) + 'display:none;background:' + GREY + ';'), lines = [];
    var tip = box(area, at(0, 0, 108, 82) + 'display:none;background:#ebebeb;' + round(8) + shadow('0 1px 5px rgba(0,0,0,0.8)'));
    for (i = 0; i < 5; i++) { lines.push(box(tip, at(8, 4 + i * 15, 92, 15) + font(12, !i, i ? GREY : BLUE) + 'line-height:15px;')); }
    var cover = box(area, at(0, 0, CW, CH) + 'background:rgba(255,255,255,0);');
    function show(on) { rule.style.display = tip.style.display = on ? 'block' : 'none'; }
    cover.onmouseout = function () { show(false); };
    cover.onmousemove = function (ev) {
      guard(function () {
        var at1 = ev.clientX - area.getBoundingClientRect().left, n = Math.max(0, Math.min(c.length - 1, Math.floor((at1 - L) / slot)));
        var b = c[n], mid = L + slot * (n + 0.5), j;
        var words = [say(DAYS[new Date(b.t).getDay()]) + ' ' + clock(b.t), say('Open {n}', { n: number(b.o) }), say('High {n}', { n: number(b.h) }), say('Low {n}', { n: number(b.l) }), say('Close {n}', { n: number(b.c) })];
        for (j = 0; j < 5; j++) { lines[j].textContent = words[j]; }
        rule.style.left = Math.round(mid) + 'px';
        tip.style.left = Math.round(mid + 120 > CW ? mid - 118 : mid + 10) + 'px';
        tip.style.top = Math.round(Math.max(T, Math.min(y(b.c) - 40, T + ph - 84))) + 'px';
        show(true);
      });
    };
  }

  // ---- window -------------------------------------------------------------

  function build() {
    var parent = window.simcity.gGlobalUIHandler.mSharedUIParent, i;
    win = native(windowParts(Math.round((parent.mWidth - W) / 2), Math.max(44, Math.round((parent.mHeight - H) / 2))), parent);
    if (!win) {
      win = drawn(windowParts(Math.max(0, Math.round((window.innerWidth - W) / 2)), Math.max(44, Math.round((window.innerHeight - H) / 2))), document.body);
      win.element(N).style.zIndex = 2147482000;
    }
    win.element(N).onmousewheel = function (ev) {
      if (ev && ev.stopPropagation) { ev.stopPropagation(); }
      if (ev && ev.preventDefault) { ev.preventDefault(); }
      return false;
    };
    win.click(CLOSE, toggle);
    function on(id, run) { win.click(id, function () { run(); draw(); }); }
    function choose(k) { on(ROW + k * 8, function () { picked = k; }); }
    function reach(k) { on(RANGE + k * 2, function () { range = k; }); }
    for (i = 0; i < GOODS.length; i++) { choose(i); }
    for (i = 0; i < RANGES.length; i++) { reach(i); }
  }

  function note() {
    if (fault) { return say('{why}, prices from {time}', { why: fault, time: clock(view.newest) }); }
    return view.still ? say('Prices are standing still') : '';
  }

  function draw() {
    var ready = !!(view && view.newest), i;
    win.show(MAIN, ready);
    win.text(NOTE, ready ? note() : '');
    win.show(WORDS, !ready);             // it lies over the chart
    if (!ready) {
      win.text(WORDS, fault || say(loading || !data ? 'Loading' : 'No prices stored yet'));
      return;
    }
    for (i = 0; i < GOODS.length; i++) {
      var g = view.goods[i], id = ROW + i * 8, on = i === picked, move = g && !view.still ? g.d24 : null, mark = win.element(id + 3);
      win.select(id, on);
      win.color(id + 1, on ? '#fff' : BLUE);
      win.color(id + 2, on ? '#fff' : GREY);
      win.color(id + 4, on ? '#fff' : GREY);
      win.text(id + 2, g ? number(g.now) : '-');
      win.text(id + 4, change(move));
      // A triangle made of borders: the game's fonts may lack an arrow sign.
      empty(mark);
      if (move !== null && Math.abs(move) >= 0.0005) {
        box(mark, at(0, 0, 0, 0) + 'border-left:5px solid transparent;border-right:5px solid transparent;border-' +
          (move > 0 ? 'bottom' : 'top') + ':7px solid ' + (on ? '#fff' : move > 0 ? UP : DOWN) + ';');
      }
    }
    for (i = 0; i < RANGES.length; i++) {
      win.select(RANGE + i * 2, i === range);
      win.color(RANGE + i * 2 + 1, i === range ? '#fff' : BLUE);
    }
    var one = view.goods[picked], normal = GOODS[picked][2], area = win.element(CHART), ends = one && lowHigh(one.h, RANGES[range][1]);
    win.text(NAME, say(GOODS[picked][1]));
    win.text(PRICE, one ? money(one.now) : '-');
    win.text(HIGH, one ? money(ends.hi) : '-');
    win.text(LOW, one ? money(ends.lo) : '-');
    win.text(NORMAL, money(normal));
    empty(area);
    if (one && one.h.length > 1) {
      candles(area, one.h, normal, RANGES[range][1], RANGES[range][2]);
    } else {
      box(area, at(0, CH / 2 - 10, CW, 20) + font(14, true, GREY) + 'text-align:center;', say(one ? 'One price so far' : 'No prices stored yet'));
    }
  }

  // Draw again only when something on the window changes.
  function refresh() {
    if (!open) { return; }
    view = data ? read(data, new Date().getTime()) : null;
    var mark = [question, loading, fault, view && view.newest].join('|');
    if (mark !== shown) {
      shown = mark;
      draw();
    }
  }

  // Escape closes the window and nothing else. Without this the game would
  // open OPTIONS as well. Only in place while the window is open.
  function catchEscape() {
    var ui = window.simcity.gGlobalUIHandler, before = ui.OnKeyUp, own = Object.prototype.hasOwnProperty.call(ui, 'OnKeyUp');
    if (keys || typeof before !== 'function') { return; }
    function mine(key) {
      var menu = null;
      try { menu = window.gUIManager.FindControlByID(OPTIONS); } catch (e) { /* not there */ }
      if (open && key === window.scrui.kKeyCodeEscape && !(menu && menu.mIsVisible)) { guard(toggle); return undefined; }
      return before.apply(this, arguments);
    }
    ui.OnKeyUp = mine;
    keys = function () {
      if (ui.OnKeyUp !== mine) { return; }
      if (own) { ui.OnKeyUp = before; } else { delete ui.OnKeyUp; }
    };
  }
  function freeEscape() { if (keys) { keys(); } keys = null; }

  function toggle() {
    open = !open;
    shown = '';
    if (open) {
      if (!win || !win.alive()) { build(); }
      win.show(N, true);
      catchEscape();
      ask();
      refresh();
    } else {
      freeEscape();
      if (win && win.alive()) { win.show(N, false); }
    }
  }

  // ---- start --------------------------------------------------------------

  // The game builds its row after this script has loaded, and may build it
  // again for another city: look every second, and add what is missing.
  function tick() {
    var ui = window.simcity && window.simcity.gGlobalUIHandler, medal = null;
    if (!ui || !ui.mSharedUIParent || !window.gUIManager || !window.scrui) { return; }
    try { medal = window.gUIManager.FindControlByID(MEDAL); } catch (e) { /* not there yet */ }
    if (open && !(medal && win && win.alive())) { toggle(); }
    if (!medal || !medal.mRootElement) { return; }
    if (!icon || !icon.alive()) {
      icon = native(iconParts(), medal) || drawn(iconParts(), medal.mRootElement);
      icon.tip(ICON, say('Market'));
      icon.click(ICON, toggle);
    }
    if (open) { ask(); refresh(); }
  }

  guard(function () {
    if (window.openscpMarket || !window.JSON || !window.XMLHttpRequest) { return; }
    window.openscpMarket = true;
    timer = window.setInterval(function () { guard(tick); }, 1000);
    tick();
  });
}());
