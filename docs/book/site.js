// Version picker, unreleased banner, build line and edit links for every page.
// version.js (written by `cargo xtask docs`) sets window.BKC_DOCS before this runs.
// The deploy writes /versions.json next to the version directories:
// {"latest": "v0.5.0", "versions": ["main", "v0.5.0"]}. Without it (a local
// build) the picker shows only this build.
(function () {
  "use strict";
  const info = window.BKC_DOCS;
  if (!info) {
    return;
  }
  const root = typeof path_to_root === "string" ? path_to_root : "";

  function el(tag, attrs, text) {
    const e = document.createElement(tag);
    for (const [k, v] of Object.entries(attrs || {})) {
      e.setAttribute(k, v);
    }
    if (text) {
      e.textContent = text;
    }
    return e;
  }

  function link(href, text) {
    return el("a", { href: href }, text);
  }

  // Pulled and generated pages: the edit button opens their real source.
  const edit = document.querySelector('a[href*="/edit/main/docs/"]');
  if (edit) {
    const page = edit.getAttribute("href").split("/edit/main/docs/")[1];
    if (info.edit[page]) {
      edit.setAttribute("href", info.edit[page]);
    }
  }

  const main = document.querySelector("#mdbook-content main") || document.querySelector("main");

  // The build line under each page.
  if (main) {
    const p = el("p", { class: "bkc-built" });
    p.append(
      info.release ? "buildkit-controller " + info.version + ", built from commit " : "Unreleased code on main, commit ",
      link(info.commitUrl, info.commit),
      ". ",
      link(root + info.changelog, info.release ? "Changes in this version" : "Unreleased changes"),
      "."
    );
    main.append(p);
  }

  // The banner on unreleased docs.
  let banner = null;
  if (!info.release && main) {
    banner = el("div", { class: "bkc-banner", role: "note" });
    banner.textContent = "These docs describe unreleased code on main.";
    main.prepend(banner);
  }

  // The version picker.
  const buttons = document.querySelector(".right-buttons");
  const picker = el("label", { class: "bkc-version", title: "Documentation version" });
  const select = el("select", { "aria-label": "Documentation version" });
  picker.append(select);
  if (buttons) {
    buttons.prepend(picker);
  }

  function fill(latest, versions) {
    select.replaceChildren();
    const names = versions.includes(info.version) ? versions : [info.version].concat(versions);
    for (const v of names) {
      let label = v;
      if (v === latest) {
        label += " (latest)";
      } else if (v === "main") {
        label += " (unreleased)";
      }
      const option = el("option", { value: v }, label);
      option.selected = v === info.version;
      select.append(option);
    }
    select.disabled = names.length < 2;
  }

  fill(null, [info.version]);
  select.addEventListener("change", function () {
    window.location.href = root + "../" + select.value + "/";
  });

  fetch(root + "../versions.json")
    .then(function (r) {
      return r.ok ? r.json() : Promise.reject(r.status);
    })
    .then(function (v) {
      fill(v.latest, v.versions || []);
      if (banner && v.latest) {
        banner.replaceChildren(
          "These docs describe unreleased code on main. The latest release is ",
          link(root + "../latest/", v.latest),
          "."
        );
      }
    })
    .catch(function () {
      // A local build has no versions.json.
    });
})();
