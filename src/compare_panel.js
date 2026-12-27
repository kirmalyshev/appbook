(() => {
  const pane = document.querySelector(".pane.pc");
  if (pane) {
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
  }

  const dataEl = document.getElementById("cmp-data");
  const panel = document.getElementById("cmpd");
  const opener = document.getElementById("cmpbar");
  if (!dataEl || !panel || !opener) return;

  const data = JSON.parse(dataEl.textContent);
  const byId = new Map();
  const aliasToId = new Map();
  for (const s of data.sets || []) {
    byId.set(s.id, s);
    if (s.alias && !aliasToId.has(s.alias)) aliasToId.set(s.alias, s.id);
  }
  const resolveSetId = raw => {
    if (byId.has(raw)) return raw;
    if (aliasToId.has(raw)) return aliasToId.get(raw);
    return null;
  };

  // Every app known to the book across all countries and card lists (own app first).
  const appMeta = new Map();
  const defaultApps = [];
  const registerApp = (slug, name) => {
    if (!appMeta.has(slug)) {
      appMeta.set(slug, name);
      defaultApps.push(slug);
    }
  };
  const cardComps = Array.isArray(data.card_comps) ? data.card_comps : [];
  if (data.app) registerApp(data.app.slug, data.app.name);
  const countryKeys = Object.keys(data.countries || {});
  if (data.primary && data.countries?.[data.primary]) {
    countryKeys.sort((a, b) => (a === data.primary ? -1 : b === data.primary ? 1 : 0));
  }
  for (const cc of countryKeys) {
    for (const c of data.countries[cc].comps || []) {
      registerApp(c.slug, c.name);
    }
  }
  for (const c of cardComps) {
    registerApp(c.slug, c.name);
  }

  const phone = matchMedia("(max-width:700px)");
  const MIN_W = 280;
  const maxWidth = () => Math.max(MIN_W, Math.floor(innerWidth * 0.78));
  const clampWidth = w => Math.max(MIN_W, Math.min(maxWidth(), Math.round(w)));
  const el = (tag, cls, text) => {
    const node = document.createElement(tag);
    if (cls) node.className = cls;
    if (text !== undefined && text !== null) node.textContent = text;
    return node;
  };
  const unique = xs => [...new Set(xs)];

  const cardsBySlug = data.cards && typeof data.cards === "object" ? data.cards : {};
  const countryNames =
    data.country_names && typeof data.country_names === "object" ? data.country_names : {};
  const hasCards = Object.values(cardsBySlug).some(xs => Array.isArray(xs) && xs.length > 0);

  // Explicit state machine for panel view: three named states, one transition table, pure transition.
  const VIEW = Object.freeze({
    FRAMES: "frames",
    HEADER: "header",
    SEARCH: "search",
  });
  const VIEW_LABELS = Object.freeze([
    [VIEW.FRAMES, "Frames"],
    [VIEW.HEADER, "Header"],
    [VIEW.SEARCH, "Search card"],
  ]);
  const VIEW_STATES = new Set(Object.values(VIEW));
  const VIEW_TRANSITIONS = Object.freeze({
    [VIEW.FRAMES]: Object.freeze([VIEW.HEADER, VIEW.SEARCH]),
    [VIEW.HEADER]: Object.freeze([VIEW.FRAMES, VIEW.SEARCH]),
    [VIEW.SEARCH]: Object.freeze([VIEW.FRAMES, VIEW.HEADER]),
  });
  const parseView = raw => (hasCards && VIEW_STATES.has(raw) ? raw : VIEW.FRAMES);
  const moveView = (from, to) => {
    if (!hasCards) return from === VIEW.FRAMES && to === VIEW.FRAMES ? VIEW.FRAMES : null;
    if (from === to && VIEW_STATES.has(from)) return to;
    return VIEW_TRANSITIONS[from]?.includes(to) ? to : null;
  };

  // One panel state value in the address, one reader, one writer; no localStorage.
  let state = { cmp: [], order: [], hide: [], w: null, view: VIEW.FRAMES };
  let phoneOpen = false;
  let appsOpen = !phone.matches;

  const hashParams = () =>
    new URLSearchParams(location.hash.includes("=") ? location.hash.slice(1) : "");

  const readState = (fromNavigation = false) => {
    const p = hashParams();
    const rawCmp = (p.get("cmp") || "").split(",").filter(Boolean);
    const cmp = unique(rawCmp.map(resolveSetId).filter(Boolean));
    const rawOrder = (p.get("order") || "").split(",").filter(Boolean);
    const order = unique(rawOrder.filter(s => appMeta.has(s)));
    const rawHide = (p.get("hide") || "").split(",").filter(Boolean);
    const hide = unique(rawHide.filter(s => appMeta.has(s)));
    const rawW = p.get("w");
    const parsedW = rawW !== null && /^\d+$/.test(rawW) ? parseInt(rawW, 10) : null;
    const w = parsedW !== null && parsedW >= MIN_W ? parsedW : null;
    const view = parseView(p.get("view"));
    state = { cmp, order, hide, w, view };
    if (fromNavigation) phoneOpen = cmp.length > 0;
  };

  const compareHashState = raw => {
    const url = new URL(raw);
    if (!url.hash.includes("=")) return "";
    const params = new URLSearchParams(url.hash.slice(1));
    const kept = new URLSearchParams();
    for (const name of ["cmp", "order", "hide", "w"]) {
      for (const value of params.getAll(name)) kept.append(name, value);
    }
    for (const value of params.getAll("view")) {
      if (VIEW_STATES.has(value)) kept.append("view", value);
    }
    return kept.toString();
  };
  const pictureOnlyHashChange = (oldURL, newURL) => {
    try {
      return compareHashState(oldURL) === compareHashState(newURL);
    } catch {
      return false;
    }
  };

  const checkedVal = name =>
    document.querySelector(`input[name="${name}"]:checked`)?.value ?? null;

  const writeState = () => {
    const p = hashParams();
    const pictureView = p.getAll("view").find(v => {
      if (VIEW_STATES.has(v)) return false;
      const want = v.replace(/^\.\//, "");
      return [...document.querySelectorAll("img")].some(
        img => (img.getAttribute("src") || "").replace(/^\.\//, "") === want
      );
    });
    for (const name of ["loc", "type", "part"]) {
      const v = checkedVal(name);
      if (v !== null) p.set(name, v);
    }
    if (state.cmp.length) {
      p.set("cmp", state.cmp.join(","));
      if (state.order.length) p.set("order", state.order.join(","));
      else p.delete("order");
      if (state.hide.length) p.set("hide", state.hide.join(","));
      else p.delete("hide");
      if (state.w !== null) p.set("w", String(Math.round(state.w)));
      else p.delete("w");
      if (hasCards && state.view !== VIEW.FRAMES) p.set("view", state.view);
      else p.delete("view");
    } else {
      for (const k of ["cmp", "order", "hide", "w", "view"]) p.delete(k);
    }
    if (pictureView) p.append("view", pictureView);
    const next = p.size
      ? "#" + p.toString().replace(/%2C/g, ",")
      : location.pathname + location.search;
    history.replaceState(null, "", next);
  };

  const setView = next => {
    const moved = moveView(state.view, next);
    if (moved === null || moved === state.view) return;
    state.view = moved;
    writeState();
    draw();
    panel.querySelector(`.view-sw button[data-view="${CSS.escape(moved)}"]`)?.focus();
  };

  const activeCountries = () => {
    const out = [];
    for (const id of state.cmp) {
      const s = byId.get(id);
      if (s && s.cc && !out.includes(s.cc)) out.push(s.cc);
    }
    return out;
  };

  const reorderVisible = newVisibleOrder => {
    const full = orderedApps(defaultApps);
    const inView = new Set(newVisibleOrder);
    const next = [...full];
    let k = 0;
    for (let i = 0; i < next.length; i++) {
      if (inView.has(next[i])) next[i] = newVisibleOrder[k++];
    }
    state.order = next;
  };

  const inClosedDetails = node => {
    let cur = node.parentElement;
    while (cur) {
      if (cur.tagName === "DETAILS" && !cur.open) {
        const sum = cur.querySelector(":scope > summary");
        if (!sum || !sum.contains(node)) return true;
      }
      cur = cur.parentElement;
    }
    return false;
  };

  const canTakeFocus = node => {
    if (!node || inClosedDetails(node)) return false;
    if (typeof node.checkVisibility === "function") {
      return node.checkVisibility({ contentVisibilityAuto: true });
    }
    return node.offsetParent !== null;
  };

  const closedSectionSummary = node => {
    let outermost = null;
    let cur = node.parentElement;
    while (cur) {
      if (cur.tagName === "DETAILS" && !cur.open) outermost = cur;
      cur = cur.parentElement;
    }
    const sum = outermost?.querySelector(":scope > summary") ?? null;
    return canTakeFocus(sum) ? sum : null;
  };

  const focusTriggerFor = setId => {
    const buttons = [...document.querySelectorAll("button.cmpb[data-cmp]")];
    const matching = buttons.filter(b => resolveSetId(b.dataset.cmp) === setId);
    const target =
      matching.find(canTakeFocus) ||
      matching.map(closedSectionSummary).find(Boolean) ||
      document.querySelector('input[name="part"]:checked');
    if (target) target.focus();
  };

  const rank = slug => {
    const i = state.order.indexOf(slug);
    return i >= 0 ? i : 10000 + defaultApps.indexOf(slug);
  };

  const orderedApps = slugs =>
    [...slugs].sort((a, b) => rank(a) - rank(b));

  const cardEntriesForCountry = ccCode => {
    const cc = data.countries[ccCode] || { query: "", comps: [] };
    const out = [];
    const seen = new Set();
    const push = item => {
      if (item && !seen.has(item.slug)) {
        seen.add(item.slug);
        out.push(item);
      }
    };
    if (data.app) push(data.app);
    for (const comp of cc.comps || []) push(comp);
    for (const comp of cardComps) push(comp);
    return out;
  };

  const activeApps = () => {
    const present = [];
    const seen = new Set();
    const push = s => {
      if (!seen.has(s) && appMeta.has(s)) {
        seen.add(s);
        present.push(s);
      }
    };
    if (data.app) push(data.app.slug);
    if (hasCards && state.view !== VIEW.FRAMES) {
      for (const ccCode of activeCountries()) {
        for (const item of cardEntriesForCountry(ccCode)) push(item.slug);
      }
    } else {
      for (const id of state.cmp) {
        const s = byId.get(id);
        const cc = s && data.countries[s.cc];
        for (const c of cc ? cc.comps : []) push(c.slug);
      }
    }
    return present;
  };

  const columnCount = () =>
    hasCards && state.view !== VIEW.FRAMES
      ? Math.max(1, activeCountries().length)
      : state.cmp.length;

  const computeDesktopWidth = () => {
    const n = columnCount();
    if (state.w !== null) return clampWidth(state.w);
    return clampWidth(Math.min(Math.max(340, n * 240 + 40), Math.floor(innerWidth * 0.62)));
  };

  const applySize = () => {
    const shown = state.cmp.length > 0 && (!phone.matches || phoneOpen);
    if (!shown) {
      panel.style.width = "";
      document.body.style.paddingRight = "";
      return;
    }
    const n = columnCount();
    if (phone.matches) {
      panel.style.width = innerWidth + "px";
      const z = Math.max(0.6, Math.min(1.25, (panel.clientWidth - 28) / 300));
      panel.style.setProperty("--z", String(z));
      document.body.style.paddingRight = "";
      return;
    }
    const w = computeDesktopWidth();
    panel.style.width = w + "px";
    document.body.style.paddingRight = w + "px";
    const avail = Math.max(220, panel.clientWidth - 32);
    const z = Math.max(0.45, Math.min(1.0, (avail - (n - 1) * 12) / n / 300));
    panel.style.setProperty("--z", String(z));
    const edge = panel.querySelector(".edge");
    if (edge) {
      edge.setAttribute("aria-valuemin", String(MIN_W));
      edge.setAttribute("aria-valuemax", String(maxWidth()));
      edge.setAttribute("aria-valuenow", String(w));
    }
  };

  const makeIcon = item => {
    const ic = el("div", "mk-ic");
    if (item.icon) {
      const img = el("img");
      img.src = item.icon;
      img.loading = "lazy";
      img.alt = "";
      ic.append(img);
    } else {
      ic.textContent = item.letter || "A";
    }
    return ic;
  };

  const makeFrames = (frames, altPrefix) => {
    const box = el("div", "mk-shots");
    if (!frames || !frames.length) {
      box.append(el("div", "mk-empty", "No screenshots yet"));
      return box;
    }
    frames.slice(0, 3).forEach((f, idx) => {
      const src = typeof f === "string" ? f : f.src;
      const slice = typeof f === "object" && f.slice ? f.slice : null;
      const a = el("a", slice ? "mk-slice" : "");
      a.href = src;
      a.target = "_blank";
      if (slice) {
        a.style.setProperty("--i", String(slice[0]));
        a.style.setProperty("--n", String(slice[1]));
      }
      const img = el("img");
      img.src = src;
      img.loading = "lazy";
      img.alt = `${altPrefix} ${idx + 1}`;
      a.append(img);
      box.append(a);
    });
    return box;
  };

  const moveApp = (colKey, ccCode, slug, delta, dirCls) => {
    const cc = ccCode && data.countries[ccCode];
    const colSlugs =
      hasCards && state.view !== VIEW.FRAMES
        ? cardEntriesForCountry(ccCode).map(item => item.slug)
        : [
            ...(data.app ? [data.app.slug] : []),
            ...(cc ? cc.comps.map(c => c.slug) : []),
          ];
    const visible = orderedApps(colSlugs).filter(s => !state.hide.includes(s));
    const idx = visible.indexOf(slug);
    const to = idx + delta;
    if (idx < 0 || to < 0 || to >= visible.length) return;
    const swapped = [...visible];
    [swapped[idx], swapped[to]] = [swapped[to], swapped[idx]];
    reorderVisible(swapped);
    writeState();
    draw();
    const targetCol = panel.querySelector(`.cw[data-col="${CSS.escape(colKey)}"]`);
    const targetRow = targetCol?.querySelector(`.srow[data-app="${CSS.escape(slug)}"]`);
    const sameBtn = targetRow?.querySelector(`.mv-btn.${dirCls}`);
    const altBtn = targetRow?.querySelector(`.mv-btn.${dirCls === "up" ? "dn" : "up"}`);
    if (sameBtn && !sameBtn.disabled) sameBtn.focus();
    else if (altBtn && !altBtn.disabled) altBtn.focus();
  };

  const makeMoveButtons = (colKey, ccCode, item, pos, total) => {
    const mv = el("div", "mv");
    const up = el("button", "mv-btn up", "↑");
    up.type = "button";
    up.disabled = pos === 0;
    up.setAttribute("aria-label", `Move ${item.name} up`);
    up.onclick = () => moveApp(colKey, ccCode, item.slug, -1, "up");
    const dn = el("button", "mv-btn dn", "↓");
    dn.type = "button";
    dn.disabled = pos === total - 1;
    dn.setAttribute("aria-label", `Move ${item.name} down`);
    dn.onclick = () => moveApp(colKey, ccCode, item.slug, 1, "dn");
    mv.append(up, dn);
    return mv;
  };

  const makeRow = (colId, ccCode, item, frames, isAd, pos, total) => {
    const row = el("div", "srow" + (isAd ? " ad" : ""));
    row.dataset.app = item.slug;
    const head = el("div", "mk-app");
    const tx = el("div", "mk-tx");
    tx.append(el("b", "", item.name), el("span", "", item.sub || ""));
    const right = el("div");
    right.append(el("div", "mk-get", "GET"));
    if (isAd) right.append(el("div", "mk-adt", "Ad"));
    head.append(makeIcon(item), tx, right, makeMoveButtons(colId, ccCode, item, pos, total));
    row.append(head, makeFrames(frames, item.name));
    return row;
  };

  const buildColumn = (set, at) => {
    const col = el("div", "cw");
    col.dataset.set = set.id;
    col.dataset.col = set.id;
    const head = el("div", "ch");
    const title = el("b", "", set.label);
    title.title = set.label;
    const of = el("span", "of", `${at + 1} of ${state.cmp.length}`);
    const rm = el("button", "cx", "✕");
    rm.type = "button";
    rm.setAttribute("aria-label", `Remove ${set.label} from compare`);
    rm.onclick = () => removeColumn(set.id, at);
    head.append(title, of, rm);

    const dev = el("div", "dev");
    const cc = data.countries[set.cc] || { query: "", comps: [] };
    if (cc.query) dev.append(el("div", "mk-top", `Search · ${cc.query}`));

    const entries = [];
    if (data.app) {
      entries.push({ item: data.app, frames: set.frames || [], isAd: !!set.ad });
    }
    for (const comp of cc.comps || []) {
      entries.push({ item: comp, frames: comp.shots || [], isAd: false });
    }
    const visible = entries
      .filter(e => !state.hide.includes(e.item.slug))
      .sort((a, b) => rank(a.item.slug) - rank(b.item.slug));

    if (!visible.length) {
      const empty = el("div", "srow");
      empty.append(el("div", "mk-empty", "All apps hidden"));
      dev.append(empty);
    } else {
      visible.forEach((entry, idx) => {
        dev.append(makeRow(set.id, set.cc, entry.item, entry.frames, entry.isAd, idx, visible.length));
      });
    }
    col.append(head, dev);
    return col;
  };

  const pickCardsFor = (slug, view, ccCode) => {
    const all = Array.isArray(cardsBySlug[slug]) ? cardsBySlug[slug] : [];
    const pool = all.filter(c =>
      view === VIEW.HEADER ? c.kind === "header" || c.kind === "phone" : c.kind === "search"
    );
    if (!pool.length) return { collected: false, cards: [], showCountry: false };
    const target = (ccCode || "").toLowerCase();
    const exact = pool.filter(c => c.country && c.country.toLowerCase() === target);
    if (exact.length) return { collected: true, cards: exact, showCountry: false };
    const generic = pool.filter(c => !c.country);
    if (generic.length) return { collected: true, cards: generic, showCountry: false };
    return { collected: true, cards: pool, showCountry: true };
  };

  const makeCardFigure = (card, appName, showCountry) => {
    const cls = [
      "scard",
      card.kind === "phone" ? "card-phone" : "",
      card.state === "none" ? "is-none" : "",
      card.state === "missing" ? "is-missing" : "",
    ]
      .filter(Boolean)
      .join(" ");
    const fig = el("figure", cls);
    fig.dataset.kind = card.kind;
    if (card.state === "found" && card.src) {
      const a = el("a", "card-media");
      a.href = card.src;
      a.target = "_blank";
      a.rel = "noopener";
      const img = el("img");
      img.src = card.src;
      img.loading = "lazy";
      img.alt = `${appName} ${card.kind}`;
      a.append(img);
      fig.append(a);
    } else if (card.state === "none") {
      fig.append(el("div", "card-empty", "none"));
    } else {
      fig.append(el("div", "card-empty", `missing file: ${card.missing || ""}`));
    }

    const meta = el("div", "card-meta");
    let hasMeta = false;
    if (card.kind === "phone") {
      meta.append(el("span", "card-tag", "phone"));
      hasMeta = true;
    }
    if (showCountry && card.country) {
      meta.append(el("span", "card-tag card-cc", card.country.toUpperCase()));
      hasMeta = true;
    }
    const textParts = [];
    if (card.medium) textParts.push(el("span", "card-medium", card.medium));
    if (card.date) textParts.push(el("span", "card-date", card.date));
    if (card.source) {
      if (card.source_href && /^https?:\/\//i.test(card.source_href)) {
        const a = el("a", "card-src", card.source_label || card.source);
        a.href = card.source_href;
        a.target = "_blank";
        a.rel = "noopener";
        textParts.push(a);
      } else {
        textParts.push(el("span", "card-src", card.source));
      }
    }
    for (const node of textParts) {
      meta.append(node);
      hasMeta = true;
    }

    if (hasMeta || card.note) {
      const cap = el("figcaption", "card-cap");
      if (hasMeta) cap.append(meta);
      if (card.note) cap.append(el("div", "card-note", card.note));
      fig.append(cap);
    }
    return fig;
  };

  const makeCardRow = (colKey, ccCode, item, view, pos, total) => {
    const row = el("div", "srow card-row");
    row.dataset.app = item.slug;
    const head = el("div", "mk-app");
    const tx = el("div", "mk-tx");
    tx.append(el("b", "", item.name), el("span", "", item.sub || ""));
    head.append(makeIcon(item), tx, makeMoveButtons(colKey, ccCode, item, pos, total));
    const cardsBox = el("div", "scards");
    const picked = pickCardsFor(item.slug, view, ccCode);
    if (!picked.collected) {
      cardsBox.append(el("div", "card-empty is-uncollected", "not collected"));
    } else {
      for (const card of picked.cards) {
        cardsBox.append(makeCardFigure(card, item.name, picked.showCountry));
      }
    }
    row.append(head, cardsBox);
    return row;
  };

  const shortSetName = (set, ccUpper) => {
    const prefix = `${ccUpper} · `;
    return set.label.startsWith(prefix) ? set.label.slice(prefix.length) : set.label;
  };

  const removeCountry = (ccCode, at) => {
    const removed = state.cmp.filter(id => byId.get(id)?.cc === ccCode);
    const remaining = state.cmp.filter(id => byId.get(id)?.cc !== ccCode);
    state.cmp = remaining;
    if (!remaining.length) phoneOpen = false;
    writeState();
    draw();
    if (remaining.length) {
      const nextCcs = activeCountries();
      const nextCc = nextCcs[Math.min(at, nextCcs.length - 1)];
      if (nextCc) {
        panel.querySelector(`.cw[data-cc="${CSS.escape(nextCc)}"] .cx`)?.focus();
      }
    } else if (removed.length) {
      focusTriggerFor(removed[0]);
    }
  };

  const buildCardColumn = (ccCode, at, totalCols, view) => {
    const col = el("div", "cw");
    col.dataset.cc = ccCode;
    col.dataset.col = ccCode;
    const head = el("div", "ch");
    const ccUpper = ccCode.toUpperCase();
    const ccName = countryNames[ccCode] || "";
    const label = ccName ? `${ccUpper} · ${ccName}` : ccUpper;
    const title = el("b", "", label);
    title.title = label;
    const of = el("span", "of", `${at + 1} of ${totalCols}`);
    const rm = el("button", "cx", "✕");
    rm.type = "button";
    rm.setAttribute("aria-label", `Remove ${label} from compare`);
    rm.onclick = () => removeCountry(ccCode, at);
    head.append(title, of, rm);

    const ccSets = state.cmp.map(id => byId.get(id)).filter(s => s && s.cc === ccCode);
    const setNames = ccSets.map(s => shortSetName(s, ccUpper)).join(" · ");
    const setsLine = setNames ? el("div", "ch-sets", setNames) : null;

    const dev = el("div", "dev cards");
    const entries = cardEntriesForCountry(ccCode);
    const visible = entries
      .filter(item => !state.hide.includes(item.slug))
      .sort((a, b) => rank(a.slug) - rank(b.slug));

    if (!visible.length) {
      const empty = el("div", "srow card-row");
      empty.append(el("div", "card-empty", "All apps hidden"));
      dev.append(empty);
    } else {
      visible.forEach((item, idx) => {
        dev.append(makeCardRow(ccCode, ccCode, item, view, idx, visible.length));
      });
    }
    if (setsLine) col.append(head, setsLine, dev);
    else col.append(head, dev);
    return col;
  };

  const syncButtons = () => {
    for (const b of document.querySelectorAll("button.cmpb[data-cmp]")) {
      const id = resolveSetId(b.dataset.cmp) || b.dataset.cmp;
      const on = state.cmp.includes(id);
      const set = byId.get(id);
      const label = set ? set.label : id;
      b.textContent = on ? "✓ In compare" : "+ Compare";
      b.setAttribute("aria-pressed", String(on));
      b.setAttribute("aria-label", on ? `Remove ${label} from compare` : `Compare ${label}`);
    }
  };

  const attachEdgeHandlers = edge => {
    edge.addEventListener("pointerdown", ev => {
      if (phone.matches) return;
      ev.preventDefault();
      edge.classList.add("dragging");
      if (edge.setPointerCapture) {
        try { edge.setPointerCapture(ev.pointerId); } catch {}
      }
      const onMove = mv => {
        state.w = clampWidth(innerWidth - mv.clientX);
        applySize();
      };
      const onUp = () => {
        edge.classList.remove("dragging");
        removeEventListener("pointermove", onMove);
        removeEventListener("pointerup", onUp);
        removeEventListener("pointercancel", onUp);
        writeState();
      };
      addEventListener("pointermove", onMove);
      addEventListener("pointerup", onUp);
      addEventListener("pointercancel", onUp);
    });

    edge.addEventListener("keydown", ev => {
      if (phone.matches) return;
      const step = ev.shiftKey ? 96 : 32;
      const cur = computeDesktopWidth();
      let next = null;
      if (ev.key === "ArrowLeft") next = clampWidth(cur + step);
      else if (ev.key === "ArrowRight") next = clampWidth(cur - step);
      else if (ev.key === "Home") next = MIN_W;
      else if (ev.key === "End") next = maxWidth();
      if (next === null) return;
      ev.preventDefault();
      state.w = next;
      applySize();
      writeState();
    });
  };

  const draw = () => {
    syncButtons();
    const prevLeft = panel.querySelector(".cols")?.scrollLeft ?? 0;
    const prevTop = panel.scrollTop;
    const prevApps = panel.querySelector("details.apps");
    if (prevApps) appsOpen = prevApps.open;

    const count = state.cmp.length;
    const shown = count > 0 && (!phone.matches || phoneOpen);
    opener.textContent = `Compare (${count})`;
    opener.setAttribute("aria-label", `Open compare panel (${count})`);
    opener.hidden = !(phone.matches && !phoneOpen && count > 0);
    panel.hidden = !shown;
    if (hasCards) panel.dataset.view = state.view;
    else delete panel.dataset.view;
    panel.replaceChildren();
    if (!shown) {
      applySize();
      return;
    }

    const edge = el("div", "edge");
    edge.setAttribute("role", "separator");
    edge.setAttribute("aria-orientation", "vertical");
    edge.setAttribute("aria-label", "Resize compare panel");
    edge.tabIndex = 0;
    edge.title = "Drag or use Left/Right arrow keys to resize";
    attachEdgeHandlers(edge);

    const bar = el("div", "bar");
    if (phone.matches) {
      const back = el("button", "bar-btn", "Back to sets");
      back.type = "button";
      back.setAttribute("aria-label", "Back to page");
      back.onclick = () => {
        phoneOpen = false;
        draw();
        opener.focus();
      };
      bar.append(back);
    }
    const closeAll = el("button", "bar-btn", "Close all");
    closeAll.type = "button";
    closeAll.setAttribute("aria-label", "Close compare panel");
    closeAll.onclick = () => {
      const firstId = state.cmp[0];
      state.cmp = [];
      phoneOpen = false;
      writeState();
      draw();
      focusTriggerFor(firstId);
    };
    bar.append(closeAll);

    if (hasCards) {
      const sw = el("div", "view-sw");
      sw.setAttribute("role", "group");
      sw.setAttribute("aria-label", "Compare view");
      for (const [val, label] of VIEW_LABELS) {
        const b = el("button", "", label);
        b.type = "button";
        b.dataset.view = val;
        b.setAttribute("aria-pressed", String(state.view === val));
        b.onclick = () => setView(val);
        sw.append(b);
      }
      bar.append(sw);
    }

    const box = el("details", "apps");
    box.open = appsOpen;
    box.append(el("summary", "", "Apps"));
    const appList = el("div", "app-list");
    for (const slug of activeApps()) {
      const label = el("label");
      const cb = el("input");
      cb.type = "checkbox";
      cb.value = slug;
      cb.checked = !state.hide.includes(slug);
      cb.onchange = () => {
        if (cb.checked) state.hide = state.hide.filter(h => h !== slug);
        else if (!state.hide.includes(slug)) state.hide = [...state.hide, slug];
        writeState();
        draw();
        const refocused = panel.querySelector(`details.apps input[value="${CSS.escape(slug)}"]`);
        if (refocused) refocused.focus();
      };
      label.append(cb, el("span", "", appMeta.get(slug)));
      appList.append(label);
    }
    box.append(appList);
    bar.append(box);

    const isCardsView = hasCards && state.view !== VIEW.FRAMES;
    const cols = el("div", isCardsView ? "cols cards-view" : "cols");
    if (isCardsView) {
      const ccs = activeCountries();
      ccs.forEach((ccCode, at) => {
        cols.append(buildCardColumn(ccCode, at, ccs.length, state.view));
      });
    } else {
      state.cmp.forEach((id, at) => {
        const s = byId.get(id);
        if (s) cols.append(buildColumn(s, at));
      });
    }

    panel.append(edge, bar, cols);
    applySize();
    cols.scrollLeft = prevLeft;
    panel.scrollTop = prevTop;
  };

  const removeColumn = (id, at) => {
    const remaining = state.cmp.filter(x => x !== id);
    state.cmp = remaining;
    if (!remaining.length) phoneOpen = false;
    writeState();
    draw();
    if (remaining.length) {
      const nextId = remaining[Math.min(at, remaining.length - 1)];
      panel.querySelector(`.cw[data-set="${CSS.escape(nextId)}"] .cx`)?.focus();
    } else {
      focusTriggerFor(id);
    }
  };

  const toggleSet = rawId => {
    const id = resolveSetId(rawId);
    if (!id) return;
    if (state.cmp.includes(id)) {
      state.cmp = state.cmp.filter(x => x !== id);
      if (!state.cmp.length) phoneOpen = false;
    } else {
      state.cmp = [...state.cmp, id];
    }
    writeState();
    draw();
  };

  // Dragging rows by pointer on desktop reorders all columns.
  panel.addEventListener("pointerdown", ev => {
    if (phone.matches || ev.target.closest("button, a, input, summary, .edge")) return;
    const row = ev.target.closest(".srow[data-app]");
    if (!row) return;
    ev.preventDefault();
    let dragged = false;
    const dev = row.parentNode;
    const onMove = mv => {
      const hit = document.elementFromPoint(mv.clientX, mv.clientY)?.closest(".srow[data-app]");
      if (!hit || hit === row || hit.parentNode !== dev) return;
      const box = hit.getBoundingClientRect();
      dev.insertBefore(row, mv.clientY < box.top + box.height / 2 ? hit : hit.nextSibling);
      dragged = true;
    };
    const onUp = () => {
      removeEventListener("pointermove", onMove);
      removeEventListener("pointerup", onUp);
      removeEventListener("pointercancel", onUp);
      if (!dragged) return;
      const seen = [...dev.querySelectorAll(".srow[data-app]")].map(r => r.dataset.app);
      reorderVisible(seen);
      writeState();
      draw();
    };
    addEventListener("pointermove", onMove);
    addEventListener("pointerup", onUp);
    addEventListener("pointercancel", onUp);
  });

  panel.addEventListener("keydown", ev => {
    if (ev.key === "Escape" && phone.matches && phoneOpen) {
      ev.preventDefault();
      phoneOpen = false;
      draw();
      opener.focus();
    }
  });

  document.addEventListener("click", ev => {
    const b = ev.target.closest("button.cmpb[data-cmp]");
    if (!b) return;
    toggleSet(b.dataset.cmp);
  });

  opener.addEventListener("click", () => {
    phoneOpen = true;
    draw();
    panel.querySelector("button")?.focus();
  });

  addEventListener("resize", applySize);
  phone.addEventListener("change", () => {
    if (!phone.matches) appsOpen = true;
    draw();
  });
  addEventListener("hashchange", ev => {
    if (pictureOnlyHashChange(ev.oldURL, ev.newURL)) return;
    readState(true);
    draw();
  });

  readState(true);
  draw();
})();
