// Shared probe helper. The first verdict wins: a later "blocked" timer never hides an earlier leak.
(function () {
  var settled = false;
  window.report = function (outcome, detail) {
    if (settled) return;
    settled = true;
    var el = document.getElementById("result");
    if (!el) return;
    el.dataset.outcome = outcome;
    el.textContent = outcome.toUpperCase() + " — " + detail;
  };
  document.addEventListener("securitypolicyviolation", function (e) {
    var el = document.getElementById("violations");
    if (el) el.textContent += "CSP " + e.effectiveDirective + " blocked " + (e.blockedURI || "inline") + "\n";
  });
})();
