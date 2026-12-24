(() => {
  const pane = document.querySelector(".pane.pc");
  if (!pane) return;

  const countryForm = pane.querySelector('[data-flt="country"]');
  if (countryForm) {
    const applyCountry = () => {
      const checked = countryForm.querySelector(":checked");
      const v = checked ? checked.value : "";
      pane.querySelectorAll("[data-country]").forEach(el => {
        el.hidden = v !== "" && el.dataset.country !== v;
      });
    };
    countryForm.addEventListener("change", applyCountry);
    applyCountry();
  }

  const def = pane.dataset.defaultCmp || "";
  const valid = new Set(
    [...pane.querySelectorAll("[data-col]")].map(c => c.dataset.col)
  );
  let on = new Set();

  const readParams = () =>
    new URLSearchParams(location.hash.includes("=") ? location.hash.slice(1) : "");

  const read = () => {
    const p = readParams();
    const raw = p.get("cmp");
    if (raw !== null) {
      on = new Set(raw.split(",").filter(id => valid.has(id)));
    } else {
      on = new Set(def && valid.has(def) ? [def] : []);
    }
  };

  const write = () => {
    const p = readParams();
    if (!p.has("part")) p.set("part", "compare");
    const v = [...on].join(",");
    if (v) p.set("cmp", v);
    else p.delete("cmp");
    history.replaceState(null, "", "#" + p.toString().replace(/%2C/g, ","));
  };

  const apply = () => {
    pane.querySelectorAll("[data-col]").forEach(c => {
      c.hidden = !on.has(c.dataset.col);
    });
    pane.querySelectorAll("[data-cmp]").forEach(b => {
      const active = on.has(b.dataset.cmp);
      b.textContent = active ? "✓ In compare" : "+ Compare";
      b.setAttribute("aria-pressed", String(active));
    });
  };

  pane.addEventListener("click", ev => {
    const b = ev.target.closest("[data-cmp]");
    if (!b) return;
    const id = b.dataset.cmp;
    if (on.has(id)) on.delete(id);
    else if (valid.has(id)) on.add(id);
    write();
    apply();
  });

  addEventListener("hashchange", () => {
    read();
    apply();
  });

  read();
  apply();
})();
