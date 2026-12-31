// OpenSCP "Save to server" button in the game's Options window.
//
// The game loads this file as an add-on script (see README.md). It adds one of
// the game's own buttons above Resume Game. The button asks the player's front
// door for a save and says in its own label how that went. Opening the window
// asks for a save too. The front door and the saver decide if one is made.
//
// With the plugin that replaces the launcher there is a second button below it,
// to log in with Discord and to log out.
//
// It also shows a short note at the top of the screen when the player has to
// know something: a city that is not saved, or a login that ended.
//
// Written for the game's 2011 WebKit: plain ES5, ASCII only.
(function () {
  'use strict';

  var OPTIONS = 185362957, HELP = 246384586, RESUME = 225389358, QUIT = 158422761;
  // The game sends every click to all its windows by number: this one is ours alone.
  var OURS = 0x5c0a0201, OURS_LOGIN = 0x5c0a0202;
  var PITCH = 36;                        // from one button to the next
  var LABEL = 'Save to server';
  var SHOWN = 6000;                      // how long a result stays in the label
  var ANSWER = 10000, END = 270000;      // one request; the whole save

  var WHY = {
    no_city: 'No city is open',
    loading: 'City is still loading',
    not_yours: 'Not your city',
    frozen: 'Reopen the city first',
    conflict: 'Reopen the city first',
    unused: 'Reopen the city first',
    kept: 'Not sent yet, will retry',
    offline: 'Server not reached',
    refused: 'Server refused the save',
    too_large: 'City is too large',
    game_silent: 'Game did not answer',
    busy: 'Another save is running',
    no_saver: 'Saving is not running',
    no_answer: 'No answer, not saved',
    not_made: 'NOT saved, try again',
    cannot: 'Not saved'
  };
  // The city is not saved, and that stays so until the player does something. When such an answer goes
  // back to "Save to server" after a moment, it is easily read as "saved".
  var HOLD = { frozen: 1, conflict: 1, unused: 1, refused: 1, too_large: 1, game_silent: 1, no_saver: 1, no_answer: 1, not_made: 1, cannot: 1 };
  // The player did not ask for the save that comes with the opening of the
  // window, so only a result he has to know is shown for it.
  var TELL = { frozen: 1, conflict: 1, unused: 1, kept: 1, offline: 1, refused: 1, too_large: 1, game_silent: 1, not_made: 1, cannot: 1 };

  // The login button: its name by how things are, and why it is not done.
  var LOGIN = { 'in': 'Log out', out: 'Log in with Discord', busy: 'Log in in your browser' };
  var NO_LOGIN = {
    city_open: 'Log out in start window',
    other_player: 'Start SimCity again',
    saving: 'Still saving, please wait',
    access_denied: 'Login was cancelled',
    not_invited: 'You are not invited',
    banned: 'Account is banned',
    sign_in_too_late: 'Login took too long',
    sign_in_no_browser: 'No browser opened',
    no_answer: 'No answer, try again'
  };

  // The note at the top of the screen, by the word the plugin gives.
  var NOTES = {
    sign_in: 'Log in with Discord in your browser, then come back to the game.',
    signed_out: 'You are not logged in, so nothing goes to the server. In your city, open Options and click "Log in with Discord", or start SimCity again.',
    kept: '{city} is not on the server yet. It is kept on this PC and sent later.',
    closed: '{city} stays closed until its last save is on the server. Try again in a minute.',
    closed_mods: '{city} stays closed: its last save was made with other mods. The file saves.txt says what you can do.',
    conflict: '{city} was changed somewhere else, so it is not saved now. Go to the main menu and open it again.',
    other_player: 'Somebody else logged in, so {city} is not saved now. Log in again and open it from the main menu.',
    other_start: 'SimCity stays with the player who was logged in first. Close SimCity and start it again to play.',
    unseen: '{city} is not saved now. Go to the main menu and open it again.',
    not_saved: '{city} is NOT saved now. Do not close the game: what you build now can be lost.',
    too_large: '{city} is too big for this server and is not saved any more.',
    lost: 'Your last changes in {city} may not be on the server. The file saves.txt says why.',
    login: 'Your login has ended. Nothing goes to the server until you log in again.',
    stopped: 'Saving does not work now. Close the game and start it again.'
  };
  // These stay until they are solved, because playing on is for nothing. The
  // others go after a while.
  var STAY = { sign_in: 1, signed_out: 1, other_start: 1, conflict: 1, other_player: 1, unseen: 1, not_saved: 1, login: 1, stopped: 1 };
  var LOOK = 10000, READ = 45000;        // between two questions; to read a note

  // The words of ../words.json, put here by ../words.py: only languages that a
  // native speaker has read. English is what the script says by itself.
  var TALK = {};

  // A text in the language of the game, with its holes filled.
  function t(text, holes) {
    var code = '', list, name;
    try { code = String(window.scrui.gUIManager.mLocaleManager.mLocaleCode).toLowerCase(); } catch (e) { /* English */ }
    list = TALK[code.slice(0, 2)];
    if (list && Object.prototype.hasOwnProperty.call(list, text)) { text = list[text]; }
    for (name in holes || {}) { text = text.split('{' + name + '}').join(holes[name]); }
    return text;
  }

  var button = null, label = null, menu = null, open = false;
  var loginButton = null, loginLabel = null, login = null, turn = 0, away = 0, broken = false;
  var run = 0, busy = false, clicked = false, back = 0, timer = 0;

  function alive(control) {
    return !!control && !control.mPrivate_IsDestroyed && !!control.mRootElement;
  }

  function guard(work) {
    return function () {
      try {
        return work.apply(null, arguments);
      } catch (e) {
        stop();                          // never disturb the game
      }
    };
  }

  function stop() {
    clearInterval(timer);
    clearTimeout(back);
    clearTimeout(away);
    run++;
    turn++;
    try {
      if (alive(button)) button.SetVisibility(false);
      if (alive(loginButton)) loginButton.SetVisibility(false);
    } catch (e) { /* it is gone */ }
  }

  function inCity() {
    var game = window.simcity.gGlobalUIHandler;
    return !!game && game.mOfflineMode === 0 && game.mActiveBoxID > 0 && !game.mIsSpectatorMode;
  }

  // -- the button

  function say(text, passing) {
    clearTimeout(back);
    if (alive(label)) label.SetRawText(text);
    if (passing) back = setTimeout(guard(function () { say(t(LABEL)); }), SHOWN);
  }

  function textOf(control) {
    var all = control.mChildren || [];
    for (var i = 0; i < all.length; i++) if (all[i].SetRawText) return all[i];
    return null;
  }

  function move(control, top, height) {
    control.SetPosition(control.mLeft, top, control.mWidth, height);
  }

  // One more of our buttons in the window `found`: like Help Center, where Resume Game is now; the group with
  // Resume Game and the panel make room. Simoder's own "Mods" button moves the same
  // parts and remembers where each was before (__simoderOrigTop), so that is
  // kept right too, whichever of the two comes first.
  function place(found, id, text, work) {
    var scrui = window.scrui;
    // The red X of the window has the number of Resume Game too and comes first, so
    // look in the group that holds Exit to Main Menu.
    var help = found.FindControlByID(HELP), quit = found.FindControlByID(QUIT);
    var group = quit && quit.mParentControl, resume = group && group.FindControlByID(RESUME), panel = group && group.mParentControl;
    if (!help || !resume || resume.mParentControl !== group || !panel || !found.ContainsControl || !found.ContainsControl(panel) || panel === found) return null;

    var plan = help.SerializeToObject(), old = group.__simoderOrigTop, top = group.mTop + resume.mTop;
    plan.controlID = id;
    plan.left = group.mLeft + resume.mLeft;
    plan.top = top;
    plan.comment = 'OpenSCP save to server';
    for (var i = 0; i < plan.children.length; i++) {
      if (plan.children[i].type !== 'cText') continue;
      delete plan.children[i].localeString;
      plan.children[i].text = text;
    }
    var made = scrui.cControlBase.Deserialize(plan, panel);
    if (!made) throw new Error('no button');
    try {
      if (!textOf(made)) throw new Error('no label');
      made.RegisterEventCallback(scrui.kMsgTypeButtonClicked, guard(work));
    } catch (e) {
      made.SetVisibility(false);         // it stands on Resume Game now
      throw e;
    }

    if (typeof old === 'number') {
      made.__simoderOrigTop = old + resume.mTop;
      group.__simoderOrigTop = old + PITCH;
    }
    move(panel, panel.mTop, panel.mHeight + PITCH);
    move(group, group.mTop + PITCH, group.mHeight);
    return made;
  }

  function add(ui) {
    var game = window.simcity && window.simcity.gGlobalUIHandler;
    if (!game || game.mOfflineMode !== 0) return;  // the game has a Save button of its own offline
    var found = ui.FindControlByID(OPTIONS);
    if (!alive(found)) return;
    var made = place(found, OURS, t(LABEL), click);
    if (!made) return;
    button = made;
    label = textOf(made);
    menu = found;
    open = false;
    askLogin('GET', '');
  }

  // -- asking for a save

  function send(method, query, done) {
    var request = new XMLHttpRequest(), over = false, limit = 0;
    var end = guard(function (doc) {
      if (over) return;
      over = true;
      clearTimeout(limit);
      done(doc);
    });
    request.onreadystatechange = function () {
      if (request.readyState !== 4) return;
      var doc = null;
      try {
        doc = JSON.parse(request.responseText);
      } catch (e) { /* not our front door */ }
      end(doc && doc.state ? doc : { state: 'no', why: request.status === 404 ? 'no_saver' : 'no_answer' });
    };
    limit = setTimeout(function () {
      end({ state: 'no', why: 'no_answer' });
      request.abort();
    }, ANSWER);
    request.open(method, window.scrui.GetRestPath() + 'openscp-local/' + query, true);
    request.send();
  }

  function ask(kind) {
    var mine = ++run, last = new Date().getTime() + END;
    busy = true;
    clicked = kind === 'button';
    say(t('Saving...'));
    send('POST', 'save?for=' + kind, function look(doc) {
      if (mine !== run) return;
      if ((doc.state === 'asked' || doc.state === 'saving') && new Date().getTime() < last) {
        setTimeout(guard(function () {
          if (mine === run) send('GET', 'save?id=' + doc.id, look);
        }), 1000);
        return;
      }
      busy = false;
      if (doc.state === 'saved') return say(t('Saved'), true);
      if (!clicked && !TELL[doc.why]) return say(t(LABEL));
      say(doc.why === 'too_often' ? t('Try again in {n} s', { n: Math.max(1, Math.min(999, doc.wait | 0)) })
        : t(WHY[doc.why] || 'Not saved'), !HOLD[doc.why]);
    });
  }

  function click() {
    if (busy) clicked = true;            // the save that runs is the answer
    else if (inCity()) ask('button');
  }

  // -- logging in and out. Only the plugin answers here; without it there is no button.

  function own(work) {                   // a fault here takes only the login button away
    return function (a) {
      if (broken) return;
      try {
        work(a);
      } catch (e) {
        broken = true;
        clearTimeout(away);
        turn++;
        try { if (alive(loginButton)) loginButton.SetVisibility(false); } catch (e2) { /* it is gone */ }
      }
    };
  }

  function name(text, passing) {
    clearTimeout(away);
    if (alive(loginLabel)) loginLabel.SetRawText(text);
    if (passing) away = setTimeout(own(function () { name(t(LOGIN[login])); }), SHOWN);
  }

  function askLogin(method, what) {
    var mine = ++turn, was = login;
    send(method, 'login' + what, own(function (doc) {
      if (mine !== turn) return;
      if (!Object.prototype.hasOwnProperty.call(LOGIN, doc.state)) {
        if (method === 'POST') {
          name(t(NO_LOGIN.no_answer), true);
          setTimeout(own(function () { if (mine === turn) askLogin('GET', ''); }), SHOWN);  // it may be done after all
        }
        else if (was === 'busy') watch();
        return;
      }
      login = doc.state;
      if (!alive(loginButton)) {
        if (!alive(menu)) return;
        loginButton = place(menu, OURS_LOGIN, t(LOGIN[login]), own(clickLogin));
        loginLabel = loginButton && textOf(loginButton);
      }
      // An old reason is no news when the window opens.
      if (doc.why && (method === 'POST' || was === 'busy')) name(t(NO_LOGIN[doc.why] || 'That did not work'), true);
      else name(t(LOGIN[login]));
      if (login === 'busy') watch();
    }));
  }

  function watch() {                     // the player is in the browser now
    var mine = turn;
    setTimeout(own(function () { if (mine === turn) askLogin('GET', ''); }), 2000);
  }

  function clickLogin() {
    name(t('One moment...'));
    askLogin('POST', login === 'in' ? '?do=out' + (window.simcity.gGlobalUIHandler.mActiveBoxID > 0 ? '' : '&city=none') : '?do=in');
  }

  // -- the note. It only shows: the mouse goes through it to the game.

  var note = null, since = {}, misses = 0;

  function hide() {
    if (note && note.parentNode) note.parentNode.removeChild(note);
    note = null;
  }

  function quiet(work) {                 // a fault here takes the note away, not the button
    return function (a) {
      try { work(a); } catch (e) { try { hide(); } catch (e2) { /* it is gone */ } }
    };
  }

  function show(list) {
    var now = new Date().getTime(), seen = {}, lines = [], i, one, key;
    for (i = 0; i < list.length; i++) {
      one = list[i];
      if (!Object.prototype.hasOwnProperty.call(NOTES, one.what)) continue;
      key = one.what + ' ' + one.box + ' ' + (one.tries || 0);
      seen[key] = Object.prototype.hasOwnProperty.call(since, key) ? since[key] : now;
      if ((STAY[one.what] || now - seen[key] < READ) && lines.length < 3) {
        lines.push(t(NOTES[one.what], { city: String(one.city || t('Your city')).slice(0, 40) }));
      }
    }
    since = seen;                        // what is solved may be said again later
    hide();
    if (!lines.length) return;
    note = document.createElement('div');
    note.style.cssText = 'position:absolute;top:70px;left:50%;width:520px;margin-left:-272px;padding:10px 12px;' +
      'background:rgb(255,255,255);border-left:8px solid rgb(226,96,10);color:rgb(40,40,40);text-align:left;' +
      'font-family:EAAGSimCityStdBk,Arial,Helvetica,sans-serif;font-size:15px;line-height:20px;' +
      '-webkit-box-shadow:0 2px 8px rgba(0,0,0,0.4);pointer-events:none;z-index:2147482500;';
    for (i = 0; i < lines.length; i++) {
      one = document.createElement('div');
      one.textContent = lines[i];
      note.appendChild(one);
    }
    document.body.appendChild(note);
  }

  function look() {
    var request = new XMLHttpRequest(), over = false, limit = 0, status = 0;
    var next = quiet(function (list) {
      if (over) return;
      over = true;
      clearTimeout(limit);
      if (list) {
        misses = 0;
        show(list);
      } else if (++misses >= 3) {        // an old front door, or none
        hide();
        if (status === 404) return;
      }
      setTimeout(quiet(look), LOOK);
    });
    request.onreadystatechange = function () {
      if (request.readyState !== 4) return;
      var doc = null;
      try { status = request.status; doc = JSON.parse(request.responseText); } catch (e) { /* not our plugin */ }
      next(doc && doc.notes && doc.notes.length >= 0 ? doc.notes : null);
    };
    limit = setTimeout(function () { next(null); request.abort(); }, ANSWER);
    request.open('GET', window.scrui.GetRestPath() + 'openscp-local/notes', true);
    request.send();
  }

  function begin() {                     // not before the game's own windows
    var ui = window.scrui && window.scrui.gUIManager, game = window.simcity && window.simcity.gGlobalUIHandler;
    if (ui && ui.mRootWindows && ui.mRootWindows.length && game && document.body) {
      if (game.mOfflineMode === 0) return look();
    }
    setTimeout(quiet(begin), 2000);
  }
  setTimeout(quiet(begin), 2000);

  // -- following the window

  var turns = 0;
  timer = setInterval(guard(function () {
    if (alive(button) && alive(menu)) {
      var now = !!menu.mIsVisible, city = inCity();
      button.SetEnabled(city);
      if (now && !open) {
        if (!busy) {
          say(t(LABEL));
          if (city) ask('menu');
        }
        if (login !== 'busy') {
          askLogin('GET', '');
        }
      }
      open = now;
      return;
    }
    // The script starts before the game's windows are there, and they can be made anew.
    var ui = window.scrui && window.scrui.gUIManager;
    if (turns++ % 4 === 0 && ui && ui.mRootWindows && ui.mRootWindows.length) add(ui);
  }), 250);
}());
