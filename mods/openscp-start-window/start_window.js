// OpenRegions in SimCity's own start window: log in with Discord, log out, and
// alerts that say what is wrong and let the player try again.
//
// The plugin (tools/player-plugin, page.rs) runs this script in the start window
// (simcity.gUpdater) with a function of Simoder, once the page is there. It then
// calls `openRegionsWindow.exchange` several times a second: that takes our
// questions to the plugin and brings its answers. The page asks nobody itself.
//
// The game begins to choose a server from this window's own script. When we are
// in time we hold that until the plugin says that there is a login and that the
// server answers. Mostly the game was faster: then the player is asked to log
// in, and the game goes on after it.
//
// Whatever goes wrong here, the game's own start window goes on without us; only
// after a log out it asks the player to start the game again.
// Written for the game's 2011 WebKit: plain ES5, ASCII only.
//
// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 the OpenSCP contributors. Free software: you can pass it on
// and change it under the GNU General Public License, version 3 or any later one.
// It comes without any warranty. The licence: https://www.gnu.org/licenses/gpl-3.0.html
(function () {
  'use strict';

  var SERVER_TEXT = '0x0f3b425d';        // the game's text for the server in our list ("Antarctica")
  var SELECT = 242326827, MAIN = 244216086, MODAL = 226514731, STATUS = 241632932, SERVER_NAME = 255529086, ROW_NAME = 255463503;
  // The game sends every click to all its windows by number: these are ours alone.
  var OURS = 0x5c0a0301, OURS_TEXT = 0x5c0a0302;
  // Below the bar, left of Play. Simoder has its "Mods" button at the left end of the same line.
  var PLACE = { left: 578, top: 543, width: 190, height: 29 }, BESIDE = { left: 390, top: 552, width: 184, height: 14 };
  var CHECK = 30000, ANSWER = 10000, FIRST = 3000, AGAIN = 2000, MISSES = 5, LATER = 20;
  // "Unable to connect to the SimCity servers": this PC, the services, anything.
  var UNREACHED = { 10015: 1, 10016: 1, 10018: 1 };

  var BUTTON = { 'in': 'Log out', out: 'Log in with Discord', busy: 'Log in in your browser' };
  // Why the last login did not work.
  var WHY = {
    access_denied: 'The login was cancelled.',
    not_invited: 'You are not invited to this server.',
    banned: 'This account is banned from this server.',
    sign_in_too_late: 'The login took too long, or the page was closed.',
    sign_in_no_browser: 'Your browser did not open.',
    busy: 'That did not work. Try again in a moment.',
    not_deleted: 'That did not work. Try again in a moment.',
    saving: 'Your last city is still being saved. Try again in a minute.'
  };

  // The words of ../words.json, put here by ../words.py: only languages that a
  // native speaker has read. English is what the script says by itself.
  var TALK = {};

  function t(text, holes) {
    var code = '', list, name;
    try { code = String(window.scrui.gUIManager.mLocaleManager.mLocaleCode).toLowerCase(); } catch (e) { /* English */ }
    list = TALK[code.slice(0, 2)];
    if (list && Object.prototype.hasOwnProperty.call(list, text)) { text = list[text]; }
    for (name in holes || {}) { text = text.split('{' + name + '}').join(holes[name]); }
    return text;
  }

  var server = '', player = '', state = null, off = false;
  var game = null, begin = null, held = null, asking = false, watching = 0, misses = 0;
  // No answer yet from a plugin; nobody knows whether a log out was done; logged out, and nobody logged in since.
  var absent = false, left = false, gone = false, blocked = false, refused = '';
  var again = null, waiting = 0, mine = false, said = false, listening = false;
  var button = null, label = null, line = null, shown = null, ours = false, failed = null;
  var page = String(new Date().getTime()) + String(Math.random()).slice(2, 10), asks = [], count = 0, words = [], beats = 0, tried = 0, checked = {}, asked = false, lineAt = 390;
  var settling = false, proved = false, passed = false, note = false;
  // Simoder's own button, not the window that it opens.
  var MODS = '[data-simoder-slot]:not([data-simoder-slot="modal.overlay"])';

  // The game writes texts as HTML.
  function plain(text) {
    return String(text).slice(0, 40).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
  }

  function has(list, key) { return Object.prototype.hasOwnProperty.call(list, key); }

  function alive(control) { return !!control && !control.mPrivate_IsDestroyed && !!control.mRootElement; }

  function guard(work) {
    return function () {
      if (off) return;
      try {
        return work.apply(null, arguments);
      } catch (e) {
        stop();
      }
    };
  }

  // For the plugin's log: how far did this script come? Fixed words only, never a name.
  function tell(word) { if (words.length < 60) words.push(word); }

  function tellOnce(word, value) {
    if (has(checked, word) && checked[word] === value) return;
    checked[word] = value;
    tell(word + (value ? '_yes' : '_no'));
  }

  // Everything back as the game had it, and what we held goes on.
  function stop() {
    var go = held, alert = failed;
    if (off) return;
    off = true;
    tell('stopped');
    // There is no button any more (`exchange` says so): the plugin opens the login page by itself again.
    held = failed = null;
    clearTimeout(watching);
    clearTimeout(waiting);
    try { close(); } catch (e) { /* it is gone */ }
    try { if (alive(button)) button.SetVisibility(false); } catch (e2) { /* it is gone */ }
    try { if (alive(line)) line.SetVisibility(false); } catch (e3) { /* it is gone */ }
    if (!left && !gone) {
      if (alert) { alert.old(); } else if (go) { go(); }
      return;
    }
    // After a log out the game must not go on: it would still play as the one before. Play is off then,
    // and the plugin opens no page: the player has to know what helps.
    sayRestart(alert);
  }

  function sayRestart(alert) {
    try {
      if (visible()) return setTimeout(function () { sayRestart(alert); }, 500);
      game.mDialogManager.ShowPrompt({ title: t('Start SimCity again'), message: t('Then you can log in. SimCity stays with the player who was logged in first.'),
        buttons: [{ text: t('Quit'), onClick: function () { failed = alert; respond('kErrorResponse_Quit'); game.ExitLauncher(); } }] });
    } catch (e4) { /* it is gone */ }
  }

  // No answer the first time: the game goes on as without us. A plugin that was only slow is still heard.
  function letGo() {
    var go = held, alert = failed;
    absent = true;
    tell('no_answer');
    held = failed = null;
    if (alert) { alert.old(); } else if (go) { go(); }
    listen(LATER);
  }

  function listen(times, wait) {
    if (listening) return;
    listening = true;
    setTimeout(guard(function () {
      listening = false;
      if (state !== null) return;
      send('GET', '', FIRST, function (doc) {
        if (!doc && (times === LATER || times === 1)) tell('no_answer_yet');
        if (doc) {
          remember(doc);
          if (doc.state === 'busy') watch();
        } else if (times > 1) { listen(times - 1); }
      });
    }), wait === undefined ? FIRST : wait);
  }

  // -- asking the plugin

  function send(method, query, wait, done) { ask(method, query, wait, guard(done)); }

  function ask(method, query, wait, done) {
    var one = { id: ++count, ask: method + ' ' + query }, limit = 0;
    one.end = function (doc) {
      if (one.over) return;
      one.over = true;
      clearTimeout(limit);
      for (var i = 0; i < asks.length; i++) if (asks[i] === one) asks.splice(i, 1);
      done(doc);
    };
    limit = setTimeout(function () { one.end(null); }, wait);
    asks.push(one);
  }

  // Called by the plugin. An answer may come twice, or never: a question stays here until it has one.
  function exchange(text) {
    var mail = null, open = [], i;
    try { mail = JSON.parse(text); } catch (e) { /* the first call has none */ }
    if (mail && mail.page === page && mail.answers) {
      for (i = 0; i < asks.length; i++) if (has(mail.answers, asks[i].id)) hand(asks[i], mail.answers[asks[i].id]);
    }
    beat();
    for (i = 0; i < asks.length; i++) if (!asks[i].heard) open.push({ id: asks[i].id, ask: asks[i].ask });
    return JSON.stringify({ page: page, asks: open, said: words, shown: usable() });
  }

  // Not inside the plugin's call: the game's own code may run from here.
  function hand(one, doc) {
    if (one.heard) return;
    one.heard = true;
    setTimeout(function () { one.end(doc && has(BUTTON, doc.state) ? doc : null); }, 0);
  }

  // Can the player log in here? If not, the plugin opens the login page by itself when the game is refused.
  function usable() {
    try { return !off && said && (seen(button) || (ours && seen(game.mDialogManager.mRootLayout.FindControlByID(MODAL)))); } catch (e) { return false; }
  }

  function announce() { said = true; }

  // Is it laid out in the window, with a size?
  function seen(control) {
    if (!alive(control) || control.mIsVisible === false) return false;
    var box = control.mRootElement.getBoundingClientRect();
    return box.width > 0 && box.height > 0 && box.left >= 0 && box.top >= 0 && box.left < window.innerWidth && box.top < window.innerHeight;
  }

  // With every call: the button comes back when the window was drawn anew, and the log gets what the player sees.
  var beat = guard(function () {
    beats++;
    if (!game || state === null) return;
    if (!alive(button) && (++tried <= 20 || tried % 20 === 0)) row();
    if (!alive(button)) return;
    tried = 0;
    if (beats % 5 !== 0) return;
    try { makeRoom(); } catch (e0) { /* then the two lie over each other */ }
    try { whatShows(); } catch (e) { tellOnce('look', false); }
  });

  // Simoder's own button may stand in the place of our line, with any width: that one stays, ours moves or goes.
  function makeRoom() {
    var slots = document.querySelectorAll(MODS), left = BESIDE.left, end = BESIDE.left + BESIDE.width, i, k;
    if (!alive(line)) return;
    for (i = 0; i < slots.length; i++) {
      var parts = slots[i].getElementsByTagName('*');
      for (k = 0; k < parts.length; k++) {
        var box = parts[k].getBoundingClientRect();
        // A button, not something as wide as the window around it.
        if (box.width < 20 || box.width > 260 || box.height < 8 || box.height > 60) continue;
        if (box.bottom > BESIDE.top && box.top < BESIDE.top + BESIDE.height && box.left < end) left = Math.max(left, Math.ceil(box.right + 8));
      }
    }
    if (left === lineAt) return;
    lineAt = left;
    line.SetVisibility(end - left >= 90);
    if (end - left >= 90) line.SetPosition(left, BESIDE.top, end - left, BESIDE.height);
    if (!note && state === 'in' && player) line.SetRawText(who());
  }

  function whatShows() {
    tellOnce('button', seen(button));
    tellOnce('line', seen(line));
    var name = game.FindControlByID(SERVER_NAME), mods = document.querySelector(MODS);
    if (server && alive(name) && name.mRootElement.textContent) tellOnce('name', name.mRootElement.textContent.indexOf(server) !== -1);
    if (mods) tellOnce('mods', mods.getBoundingClientRect().width > 0);
  }

  // A server list that was open before we knew the name. The game gives it again to everything it makes from now on.
  function nameRows() {
    try {
      var list = game.mServerSelectScroller, rows = (list && list.mChildren) || [], hosts = game.mHostsList || [];
      for (var i = 0; i < rows.length && i < hosts.length; i++) {
        rows[i].FindControlByID(ROW_NAME).SetLocaleText(new window.scrui.cLocaleString('Launcher.json', hosts[i].name, ''));
      }
      if (rows.length) tell('list_yes');
    } catch (e) { tell('list_no'); }
  }

  function remember(doc) {
    state = doc.state;
    var before = server;
    server = typeof doc.server === 'string' ? doc.server : '';
    if (server !== before) nameRows();
    player = typeof doc.player === 'string' ? doc.player : '';
    misses = 0;
    row();
  }

  function called() { return plain(server || 'OpenRegions'); }

  // -- the game's own dialog. It has three buttons, the first one is the lowest.

  // The game has taken the dialog away before it tells us of the click.
  function pressed(work) {
    return guard(function () {
      ours = false;
      shown = again = null;
      work();
    });
  }

  function dialog(what, title, message, first, more) {
    again = function () { dialog(what, title, message, first, more); };
    if (!ours && visible()) return later();  // the game asks something itself
    var list = [
      { text: t('Quit'), onClick: pressed(function () { respond('kErrorResponse_Quit'); game.ExitLauncher(); }) }
    ];
    if (what === 'passing') {
      // Not in the way of playing: whatever failed, the player may leave it at that. "OK" is the same in every language.
      list.push({ text: 'OK', onClick: pressed(function () { passed = true; held = null; settle(); }) });
    } else if (what !== 'left') {
      list.push({ text: t('Single-player'), onClick: pressed(function () {
        var scrui = window.scrui;
        scrui.PostGameCommand(scrui.BuildCommand([window.simcity.kSwitchToSingleplayerAndQuitAndRestart]));
      }) });
    }
    if (first) list.push({ text: first, onClick: pressed(more) });
    var same = again;
    close();
    again = same;
    shown = what + message;
    ours = mine = true;
    try {
      game.mDialogManager.ShowPrompt({ title: title, message: message, buttons: list });
    } finally {
      mine = false;
    }
    announce();
  }

  // Ours comes (back) when the game's own dialog is gone, if it is still needed.
  function later() {
    clearTimeout(waiting);
    waiting = setTimeout(guard(function () {
      if (!again || !(held || failed || left)) return;
      if (visible()) return later();
      again();
    }), 500);
  }

  function visible() {
    var box = game.mDialogManager.mRootLayout.FindControlByID(MODAL);
    return !!box && !!box.mIsVisible;
  }

  function close() {
    again = null;
    if (!ours) return;
    ours = false;
    shown = null;
    // What the game does at a click: it takes its listeners and the dialog away.
    game.mDialogManager.HandleButtonClick({ context: game.mDialogManager });
  }

  // The game waits for an answer to an alert of its own that we show in our words.
  function respond(word) {
    var alert = failed;
    failed = null;
    if (alert) window.gErrorManager.SendErrorResponse(window.scrui[word], alert.data);
  }

  function askLogin(why) {
    asked = true;
    var message = t('Log in with Discord to play on {server}. The login page opens in your own browser.', { server: called() });
    if (why) message = t(has(WHY, why) ? WHY[why] : 'That did not work.') + ' ' + message;
    dialog('out', t('You are not logged in'), message, t('Log in with Discord'), logIn);
  }

  function askWait() {
    var message = t('Finish the login in your browser. SimCity then goes on by itself.');
    if (shown === 'busy' + message && visible()) return;
    dialog('busy', t('Log in in your browser'), message, t('Open the page again'), logIn);
  }

  function askAgain(passing) {
    asked = true;
    dialog(passing ? 'passing' : 'away', t('No connection'), t('{server} cannot be reached right now.', { server: called() }) + ' ' +
      t('Try again in a moment.'), t('Try again'), check);
  }

  // `why` is the plugin's word, `note` why a log out was not done.
  function askOther(why, note) {
    var message = why === 'login_refused' ? t('{server} does not take this login. Log out, and log in again.', { server: called() })
      : t('This account may not play on {server}.', { server: called() });
    refused = why;
    dialog('other', t('You cannot play here'), (note ? note + ' ' : '') + message, t('Log out'), logOut);
  }

  // The plugin lets nobody else than the first player through, whatever the game does.
  function askSwitch(note) {
    refused = 'other_player';
    block();
    dialog('other', t('Start SimCity again'), (note ? note + ' ' : '') +
      t('SimCity stays with the player who was logged in first. Close SimCity and start it again to play.'), t('Log out'), logOut);
  }

  function askRestart() {
    left = true;
    block();
    dialog('left', t('Start SimCity again'), t('Then you can log in. SimCity stays with the player who was logged in first.'));
  }

  function block() {
    var play = game.FindControlByID(game.mControlIds.PLAY_BUTTON);
    if (!play || play.mEnabled) blocked = true;
    game.SetEnabledPlayButton(false);
  }

  // -- holding the game until it can go on

  function goOn() {
    var go = held;
    held = null;
    gone = false;
    close();
    // Only what we switched off ourselves; from here on the game does it as always.
    if (blocked) game.SetEnabledPlayButton(true);
    blocked = false;
    if (go) setTimeout(function () { try { go(); } catch (e) { stop(); } }, 0);
    settle();
  }

  // The game gives its next waiting alert at once, inside our answer: one more of these says nothing any more.
  function settle() {
    settling = true;
    try { respond('kErrorResponse_Okay'); } finally { settling = false; }
  }

  function check() {
    if (left) return askRestart();
    if (asking) return;
    asking = true;
    clearTimeout(watching);
    // Is the plugin there at all? This file can be left behind without it, and then the game must not wait for us.
    if (state === null) {
      return send('GET', '', FIRST, function (doc) {
        asking = false;
        if (!doc) return letGo();
        remember(doc);
        check();
      });
    }
    send('GET', '?for=start', CHECK, function (doc) {
      if (doc) {
        asking = false;
        remember(doc);
        return take(doc);
      }
      // The server is slow, or the plugin is gone.
      send('GET', '', ANSWER, function (now) {
        asking = false;
        if (!now) return stop();
        remember(now);
        now.why = 'server_away';
        take(now);
      });
    });
  }

  // What the plugin says, for the player.
  function take(doc) {
    if (left) return askRestart();
    if (doc.state === 'busy') {
      if (held) askWait();
      return watch();
    }
    if (!held) return;
    if (doc.why === 'server_away') return askAgain();
    if (doc.state === 'out') return askLogin(doc.why);
    if (doc.why === 'other_player') return askSwitch();
    if (doc.why === 'not_allowed' || doc.why === 'login_refused') return askOther(doc.why);
    refused = '';
    goOn();
  }

  // The player is in the browser now.
  function watch() {
    clearTimeout(watching);
    watching = setTimeout(guard(function () {
      if (asking) return;
      send('GET', '', ANSWER, function (doc) {
        if (!doc) return ++misses < MISSES ? watch() : stop();
        remember(doc);
        if (doc.state === 'in' && held) return check();
        take(doc);
      });
    }), AGAIN);
  }

  function logIn() {
    if (left) return askRestart();
    send('POST', '?do=in', ANSWER, function (doc) {
      if (!doc && ++misses > 1) return stop();
      if (!doc) return held ? askLogin('no_answer') : watch();
      remember(doc);
      if (doc.state === 'in' && held) return check();
      take(doc);
    });
  }

  function logOut() {
    row(t('One moment...'));
    send('POST', '?do=out&city=none', CHECK, function (doc) {
      if (doc) return loggedOut(doc);
      // A slow server: it may be done all the same.
      send('GET', '', ANSWER, function (now) {
        if (!now || now.state !== 'out') return askRestart();
        loggedOut(now);
      });
    });
  }

  function loggedOut(doc) {
    remember(doc);
    // The same player may log in again and go on, as with "Select server". For another one the plugin says `other_player`.
    if (doc.state === 'out') {
      refused = '';
      gone = true;
      held = retry;
      block();
      return askLogin();
    }
    var note = t(has(WHY, doc.why) ? WHY[doc.why] : 'That did not work.');
    row('', note);
    if (held) { if (refused === 'other_player') { askSwitch(note); } else if (refused) { askOther(refused, note); } else { check(); } }
  }

  // -- the line and the button in the window itself

  function textOf(control) {
    var all = control.mChildren || [];
    for (var i = 0; i < all.length; i++) if (all[i].SetRawText) return all[i];
    return null;
  }

  // Like "Select server", from the game's own description of it.
  function place() {
    var scrui = window.scrui, like = game.FindControlByID(SELECT), main = game.FindControlByID(MAIN), i;
    var status = game.FindControlByID(STATUS), words;
    if (!alive(like) || !alive(main) || !alive(status)) return;
    var plan = like.SerializeToObject();
    plan.controlID = OURS;
    plan.left = PLACE.left;
    plan.top = PLACE.top;
    plan.width = PLACE.width;
    plan.height = PLACE.height;
    plan.comment = 'OpenRegions login';
    delete plan.tooltip;
    for (i = 0; i < plan.children.length; i++) {
      if (plan.children[i].type !== 'cText') continue;
      delete plan.children[i].localeString;
      plan.children[i].text = '';
      plan.children[i].left = 0;
      plan.children[i].width = PLACE.width;
    }
    button = scrui.cControlBase.Deserialize(plan, main);
    button.SetEnabled(true);              // "Select server" may be off at this moment
    label = textOf(button);
    words = status.SerializeToObject();
    words.controlID = OURS_TEXT;
    words.comment = 'OpenRegions login';
    words.visibility = true;
    words.text = '';
    delete words.localeString;
    for (i in BESIDE) words[i] = BESIDE[i];
    line = scrui.cControlBase.Deserialize(words, main);
    if (!label || !line.SetRawText) throw new Error('no label');
    lineAt = BESIDE.left;
    if (line.SetIgnoreMouse) line.SetIgnoreMouse(true);
    button.RegisterEventCallback(scrui.kMsgTypeButtonClicked, guard(function () {
      if (state === 'in' && !left) logOut(); else logIn();
    }));
  }

  // With less room (see `makeRoom`) a longer name stands alone, beside "Log out".
  function who() {
    var name = player.length > 16 ? player.slice(0, 15) + '...' : player;
    return lineAt > BESIDE.left && name.length > 9 ? plain(name) : t('Logged in as {player}', { player: plain(name) });
  }

  function row(name, text) {
    if (!game || !game.mControlIds) return;
    if (!alive(button)) place();
    if (!alive(button)) return;
    note = !!text;
    label.SetRawText(name || t(BUTTON[state]));
    line.SetRawText(text || (state === 'in' ? (player ? who() : t('You are logged in'))
      : t('Needed to play')));
    announce();
  }

  // -- following the game

  // The game's own step to a server, which we hold. A second one takes the place of the first.
  function hold(self, args) {
    passed = false;
    held = function () { begin.apply(self, args); };
    check();
  }

  function retry() {
    // The server has just answered. What the game cannot get now is something else: that alert gets an "OK".
    proved = true;
    passed = false;
    setTimeout(function () { proved = false; }, 20000);
    game.mInSelectServer = false;
    begin.call(game, game.mSelectServerHaveDoneAutoFlow ? 1 : 0);
  }

  function startWindow() {
    var late = game.mSelectServerHaveDoneAutoFlow === true;
    tell(late ? 'late' : 'ready');
    begin = game.StartWorldSelectionFlow;
    game.StartWorldSelectionFlow = function () {
      if (left && this.mOfflineMode !== 1) {
        try { askRestart(); } catch (e) { /* then nothing happens at all */ }
        return;
      }
      if (off || this.mOfflineMode === 1 || (absent && state === null)) return begin.apply(this, arguments);
      var self = this, args = arguments;
      try {
        hold(self, args);
      } catch (e) {
        stop();
      }
    };
    // "Unable to connect to the SimCity servers. Please try again." had no button for that.
    var timer = setInterval(function () {
      var box = game.mErrorDialogManager;
      if (off) return clearInterval(timer);
      if (!box || !game.mDialogManager) return;
      clearInterval(timer);
      var talk = game.mDialogManager, prompt = talk.ShowPrompt;
      talk.ShowPrompt = function () {
        if (!off && !mine && ours) {     // the game's own dialog takes the place of ours
          ours = false;
          shown = null;
          later();
        }
        return prompt.apply(this, arguments);
      };
      var old = box.ShowErrorModal;
      box.ShowErrorModal = function (data) {
        var self = this, args = arguments;
        if (off || !data || !has(UNREACHED, data.code) || game.mOfflineMode === 1 || (absent && state === null)) return old.apply(self, args);
        if (settling) return window.gErrorManager.SendErrorResponse(window.scrui.kErrorResponse_Okay, data);
        // The game shows the same one once in so many seconds. We keep to that when the player has said "OK".
        if (passed && state === 'in' && data.timeSinceLastModal < data.noRepeatModalSeconds) return old.apply(self, args);
        try {
          if (failed) respond('kErrorResponse_Okay');  // one at a time
          // Given back later on, it must not be taken for one that the game has just shown.
          failed = { data: data, old: function () { delete data.timeSinceLastModal; old.apply(self, args); } };
          held = retry;
          if (left) { askRestart(); } else if (state === 'in' && refused !== 'other_player') { askAgain(proved); } else { check(); }
        } catch (e) {
          stop();
        }
      };
      // The game was faster: nothing to hold any more, but the player still gets the button and is asked to log in.
      if (late && !held && !left && game.mOfflineMode !== 1) {
        // Without a login its first try is lost: another one after it. With a login it is on its way already.
        held = function () { if (asked) retry(); };
        check();
      } else if (state === null && !asking && game.mOfflineMode !== 1) {
        listen(LATER, 0);  // the button, also when the game asks for no server yet
      }
    }, 50);
  }

  // The server in our list has the number of one of the game's texts.
  function names() {
    var texts = window.scrui.gUIManager.mLocaleManager, old = texts.GetLocalizedText;
    texts.GetLocalizedText = function (file, id, done) {
      if (!off && server && id === SERVER_TEXT) return done(plain(server));
      return old.apply(this, arguments);
    };
  }

  // The page may still be starting. Its texts are there later than its window, so the two do not wait for each other.
  var named = false, found = false, turns = 0, look = guard(function () {
    var ui = window.scrui && window.scrui.gUIManager, simcity = window.simcity;
    if (!named && ui && ui.mLocaleManager && ui.mLocaleManager.GetLocalizedText) {
      named = true;
      names();
    }
    if (!found && simcity && simcity.gUpdater && simcity.gUpdater.StartWorldSelectionFlow) {
      found = true;
      game = simcity.gUpdater;
      startWindow();
    }
    if (found) {
      if (named || ++turns > 1200) clearInterval(looking);
    } else if (++turns > 1200) {
      clearInterval(looking);
    }
  }), looking = setInterval(look, 25);
  window.openRegionsWindow = { exchange: exchange };
  look();
}());
