// Side menu of narrow screens, and the language list of the header.
(function () {
  var burger = document.querySelector(".burger"), body = document.body;
  var lang = document.querySelector(".lang");
  function menu(open) {
    body.classList.toggle("menu", open);
    burger.setAttribute("aria-expanded", open);
  }
  burger.addEventListener("click", function () { menu(!body.classList.contains("menu")); });
  document.querySelector(".scrim").addEventListener("click", function () { menu(false); });
  document.querySelector(".drawer").addEventListener("click", function (e) { if (e.target.closest("a")) menu(false); });
  document.addEventListener("click", function (e) { if (!lang.contains(e.target)) lang.open = false; });
  document.addEventListener("keydown", function (e) { if (e.key === "Escape") { menu(false); lang.open = false; } });
})();

// Copy buttons of the landing page.
document.querySelectorAll("[data-copy]").forEach(function (b) {
  b.addEventListener("click", function () {
    navigator.clipboard.writeText(b.dataset.copy).then(function () {
      b.classList.add("done");
      setTimeout(function () { b.classList.remove("done"); }, 1200);
    });
  });
});

// Client-side search over search.json (built together with the pages).
(function () {
  var q = document.getElementById("q"), box = document.getElementById("results"), data = null;
  if (!q) return;
  var root = location.pathname.replace(/\/(en|pt|es|zh)\/[^/]*\/?$/, "/");
  function load(cb) {
    if (data) return cb();
    fetch(root + "search.json").then(function (r) { return r.json(); }).then(function (d) { data = d; cb(); });
  }
  function run() {
    var t = q.value.trim().toLowerCase();
    if (t.length < 2) { box.hidden = true; return; }
    var words = t.split(/\s+/), hits = [];
    data.forEach(function (p) {
      if (p.l !== window.ELFO_LANG) return;
      var hay = (p.t + " " + p.x).toLowerCase(), score = 0;
      for (var i = 0; i < words.length; i++) {
        var at = hay.indexOf(words[i]);
        if (at < 0) return;
        score += p.t.toLowerCase().indexOf(words[i]) >= 0 ? 0 : 1 + at / 10000;
      }
      var at0 = hay.indexOf(words[0]);
      hits.push({ s: score, u: p.u, t: p.t, e: p.x.substr(Math.max(0, at0 - 40), 110) });
    });
    hits.sort(function (a, b) { return a.s - b.s; });
    box.innerHTML = hits.slice(0, 8).map(function (h) {
      return '<a href="' + root + h.u + '">' + h.t + "<small>…" + h.e.replace(/</g, "&lt;") + "…</small></a>";
    }).join("") || '<a href="#">—</a>';
    box.hidden = false;
  }
  q.addEventListener("input", function () { load(run); });
  document.addEventListener("click", function (e) { if (e.target !== q) box.hidden = true; });
})();
