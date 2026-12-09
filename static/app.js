/* deck-bridge UI: vanilla JS, no build step, no framework.
 * Every mutation talks to Deck through the bridge's own /api routes, so the browser never holds
 * credentials and an agent writing to the same API sees identical state. */

(() => {
  "use strict";

  const raw = document.getElementById("board-data").textContent;
  const initial = JSON.parse(raw);
  const state = {
    board: initial.board,
    stacks: initial.stacks,
    editing: null,   // card currently open in the modal
    editingStack: null,
    original: null,  // field values as loaded, so Save only sends real changes
    moving: new Set(), // card ids with a move in flight
    filter: "",
  };

  const $ = (id) => document.getElementById(id);
  const boardEl = $("board");
  const statusEl = $("status");
  const modal = $("modal");

  /* ---------- helpers ---------- */

  function setStatus(text, isError = false) {
    statusEl.textContent = text;
    statusEl.classList.toggle("err", isError);
    if (text) setTimeout(() => { if (statusEl.textContent === text) statusEl.textContent = ""; }, 2500);
  }

  async function api(path, opts = {}) {
    const res = await fetch(path, {
      headers: { "Content-Type": "application/json" },
      ...opts,
    });
    if (res.status === 401) {
      window.location.href = "/login";
      throw new Error("Signed out");
    }
    if (!res.ok) {
      let detail = res.statusText;
      try { detail = (await res.json()).error || detail; } catch (_) {}
      throw new Error(detail);
    }
    return res.status === 204 ? null : res.json();
  }

  function el(tag, cls, text) {
    const node = document.createElement(tag);
    if (cls) node.className = cls;
    if (text !== undefined && text !== null) node.textContent = text;
    return node;
  }

  // Deck stores UTC, but a card is "due" on a calendar day where the user is. Compare local
  // calendar days, not instants, or a card due today reads as overdue after 19:00 in UTC-5.
  function localDate(value) {
    const d = value instanceof Date ? value : new Date(value);
    if (Number.isNaN(d.getTime())) return "";
    const p = (n) => String(n).padStart(2, "0");
    return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`;
  }

  function dueInfo(duedate) {
    if (!duedate) return null;
    const d = new Date(duedate);
    if (Number.isNaN(d.getTime())) return null;
    const today = new Date();
    const a = new Date(d.getFullYear(), d.getMonth(), d.getDate());
    const b = new Date(today.getFullYear(), today.getMonth(), today.getDate());
    const days = Math.round((a - b) / 86400000);
    const label = d.toLocaleDateString(undefined, { month: "short", day: "numeric" });
    const cls = days < 0 ? "overdue" : days <= 2 ? "soon" : "";
    return { label, cls };
  }

  /* ---------- rendering ---------- */

  function render() {
    boardEl.replaceChildren();
    for (const stack of state.stacks) {
      boardEl.appendChild(renderColumn(stack));
    }
    const cards = state.stacks.reduce((n, s) => n + s.cards.length, 0);
    const visible = state.stacks.reduce(
      (n, s) => n + s.cards.filter(matchesFilter).length, 0);
    const meta = $("boardMeta");
    if (meta) {
      meta.textContent = state.filter
        ? `${visible} of ${cards} cards · ${state.stacks.length} lists`
        : `${cards} cards · ${state.stacks.length} lists`;
    }
  }

  function renderColumn(stack) {
    const col = el("section", "column");
    col.dataset.stackId = stack.id;

    const head = el("div", "column-head");
    head.appendChild(el("span", "column-title", stack.title));
    head.appendChild(el("span", "count", String(stack.cards.length)));
    const add = el("button", "add", "+");
    add.type = "button";
    add.title = "New card";
    add.onclick = () => openComposer(stack, col);
    head.appendChild(add);
    col.appendChild(head);

    const list = el("div", "cards");
    for (const card of stack.cards) {
      if (!matchesFilter(card)) continue;
      list.appendChild(renderCard(card, stack));
    }
    if (!list.children.length) list.appendChild(el("div", "empty", "No cards"));
    col.appendChild(list);

    const foot = el("button", "add-foot", "＋ Add a card");
    foot.type = "button";
    foot.onclick = () => openComposer(stack, col);
    col.appendChild(foot);

    col.addEventListener("dragover", (e) => {
      e.preventDefault();
      col.classList.add("drag-over");
    });
    col.addEventListener("dragleave", () => col.classList.remove("drag-over"));
    col.addEventListener("drop", (e) => {
      e.preventDefault();
      col.classList.remove("drag-over");
      // Anything can be dropped on a column, including selected text from another page.
      let data = null;
      try {
        data = JSON.parse(e.dataTransfer.getData("text/plain") || "{}");
      } catch (_) {
        return;
      }
      if (data && typeof data === "object" && data.cardId && data.fromStack !== stack.id) {
        moveCard(data, stack);
      }
    });

    return col;
  }

  function renderCard(card, stack) {
    const node = el("article", "card");
    node.draggable = true;
    node.dataset.cardId = card.id;
    node.dataset.stackId = stack.id;

    node.appendChild(el("div", "card-title", card.title));

    const desc = (card.description || "").replace(/[#*_>`]/g, "").trim();
    if (desc) node.appendChild(el("div", "card-desc", desc));

    // Tiny decorative 12px stroke icons; the adjacent text carries the meaning.
    const ICONS = {
      hash: "M4.5 1.5 3.5 10.5M8.5 1.5l-1 9M1.5 4h9M1.5 8h9",
      calendar: "M2 3h8a.5.5 0 0 1 .5.5v6.5a.5.5 0 0 1-.5.5H2a.5.5 0 0 1-.5-.5V3.5A.5.5 0 0 1 2 3ZM1.5 5.5h9M4 1.5v3M8 1.5v3",
      comment: "M2 2h8a1 1 0 0 1 1 1v4.5a1 1 0 0 1-1 1H5.5L3 10.5V8.5H2a1 1 0 0 1-1-1V3a1 1 0 0 1 1-1Z",
    };
    const icon = (name) => {
      const NS = "http://www.w3.org/2000/svg";
      const svg = document.createElementNS(NS, "svg");
      svg.setAttribute("class", "foot-icon");
      svg.setAttribute("viewBox", "0 0 12 12");
      svg.setAttribute("width", "12");
      svg.setAttribute("height", "12");
      svg.setAttribute("aria-hidden", "true");
      svg.setAttribute("focusable", "false");
      const path = document.createElementNS(NS, "path");
      path.setAttribute("d", ICONS[name]);
      svg.appendChild(path);
      return svg;
    };
    const meta = (cls, name, text, srSuffix) => {
      const span = el("span", cls);
      span.appendChild(icon(name));
      span.appendChild(document.createTextNode(text));
      if (srSuffix) span.appendChild(el("span", "sr-only", srSuffix));
      return span;
    };

    const foot = el("div", "card-foot");
    const idTag = meta("card-id", "hash", String(card.id));
    idTag.title = `Card #${card.id}`;
    foot.appendChild(idTag);
    const due = dueInfo(card.duedate);
    if (due) foot.appendChild(meta(`due ${due.cls}`, "calendar", due.label));
    if (card.labels && card.labels.length) {
      const chips = el("span", "chips");
      for (const label of card.labels) {
        const chip = el("span", "chip dot", label.title);
        chip.style.setProperty("--c", `#${label.color || "4f8cff"}`);
        chips.appendChild(chip);
      }
      foot.appendChild(chips);
    }
    if (card.commentsCount) {
      const n = card.commentsCount;
      const c = meta("comment-count", "comment", String(n), n === 1 ? " comment" : " comments");
      c.title = `${n} comment${n === 1 ? "" : "s"}`;
      foot.appendChild(c);
    }
    // Divider separating the id (metadata) from the card's attributes, only if any follow.
    if (foot.children.length > 1) {
      const sep = el("span", "foot-sep");
      sep.setAttribute("aria-hidden", "true");
      idTag.after(sep);
    }
    node.appendChild(foot);

    node.addEventListener("dragstart", (e) => {
      node.classList.add("dragging");
      e.dataTransfer.setData("text/plain", JSON.stringify({ cardId: card.id, fromStack: stack.id }));
      e.dataTransfer.effectAllowed = "move";
    });
    node.addEventListener("dragend", () => node.classList.remove("dragging"));
    node.addEventListener("click", () => openCard(card, stack));
    return node;
  }

  function matchesFilter(card) {
    if (!state.filter) return true;
    const hay = `${card.title} ${card.description || ""}`.toLowerCase();
    return hay.includes(state.filter);
  }

  /* ---------- create ---------- */

  function openComposer(stack, col) {
    if (col.querySelector(".composer")) return;
    const wrap = el("div", "composer");
    const box = el("textarea");
    box.rows = 3;
    box.placeholder = "Card title — Enter to add, Esc to cancel";
    wrap.appendChild(box);
    col.appendChild(wrap);
    box.focus();

    let busy = false;
    const commit = async () => {
      if (busy) return;
      const title = box.value.trim();
      if (!title) return wrap.remove();
      busy = true;
      box.disabled = true;
      try {
        const card = await api(`/api/boards/${state.board.id}/stacks/${stack.id}/cards`, {
          method: "POST",
          body: JSON.stringify({ title }),
        });
        stack.cards.push(card);
        wrap.remove();
        render();
        setStatus("Added");
      } catch (err) {
        setStatus(err.message, true);
      } finally {
        busy = false;
        box.disabled = false;
      }
    };

    box.addEventListener("keydown", (e) => {
      if (e.key === "Enter" && !e.shiftKey) { e.preventDefault(); commit(); }
      if (e.key === "Escape") wrap.remove();
    });
  }

  /* ---------- move ---------- */

  async function moveCard(data, targetStack) {
    if (!data || !data.cardId) return;
    // The DOM is not re-rendered until the request returns, so a second drag would find the card
    // in its old stack again and add it to a second column.
    if (state.moving.has(data.cardId)) return;
    state.moving.add(data.cardId);
    const source = state.stacks.find((s) => s.id === data.fromStack);
    const card = source && source.cards.find((c) => c.id === data.cardId);
    if (!card) { state.moving.delete(data.cardId); return; }
    const order = targetStack.cards.length;
    try {
      await api(`/api/boards/${state.board.id}/cards/${card.id}/move`, {
        method: "POST",
        body: JSON.stringify({ target_stack: targetStack.id, order }),
      });
      source.cards = source.cards.filter((c) => c.id !== card.id);
      card.stackId = targetStack.id;
      targetStack.cards.push(card);
      render();
      setStatus("Moved");
    } catch (err) {
      setStatus(err.message, true);
    } finally {
      state.moving.delete(data.cardId);
    }
  }

  /* ---------- modal ---------- */

  async function renderDescription(text, cardId) {
    const box = $("cardRendered");
    if (!text || !text.trim()) {
      box.replaceChildren(el("div", "empty", "No description"));
      return;
    }
    try {
      const r = await api("/api/markdown", {
        method: "POST",
        body: JSON.stringify({ text }),
      });
      // A slow render must not overwrite whichever card is open now.
      if (cardId != null && state.editing?.id !== cardId) return;
      // Server-rendered and sanitised by ammonia before it ever reaches the DOM.
      box.innerHTML = r.html;
    } catch (_) {
      box.textContent = text;
    }
  }

  function setDescMode(editing) {
    const ta = $("cardDescription");
    const rendered = $("cardRendered");
    ta.classList.toggle("hidden", !editing);
    rendered.classList.toggle("hidden", editing);
    $("descMode").textContent = editing ? "Editing markdown" : "Rendered";
    $("toggleEdit").textContent = editing ? "Preview" : "Edit";
    if (editing) ta.focus();
  }

  function openCard(card, stack) {
    state.editing = card;
    state.editingStack = stack;
    $("cardTitle").value = card.title;
    $("cardDescription").value = card.description || "";
    state.original = {
      title: card.title,
      description: card.description || "",
      duedate: card.duedate || "",
    };
    setDescMode(false);
    renderDescription(card.description || "", card.id);
    $("cardDue").value = card.duedate ? localDate(card.duedate) : "";
    $("cardStack").textContent = `#${card.id} in ${stack.title}`;

    const labels = $("cardLabels");
    labels.replaceChildren();
    for (const label of card.labels || []) {
      const chip = el("span", "chip dot", label.title);
      chip.style.setProperty("--c", `#${label.color || "4f8cff"}`);
      labels.appendChild(chip);
    }

    modal.classList.remove("hidden");
    $("cardTitle").focus();
    loadComments(card.id);
  }

  function closeCard() {
    modal.classList.add("hidden");
    state.editing = null;
    state.editingStack = null;
  }

  async function saveCard() {
    const card = state.editing;
    if (!card) return;
    try {
      // Send only what changed: the server re-reads the card, so untouched fields keep whatever
      // an agent wrote in the meantime instead of being overwritten with stale values.
      const patch = {};
      const title = $("cardTitle").value.trim() || card.title;
      if (title !== state.original.title) patch.title = title;
      const description = $("cardDescription").value;
      if (description !== state.original.description) patch.description = description;

      const dueInput = $("cardDue").value;
      const originalDay = state.original.duedate ? localDate(state.original.duedate) : "";
      if (dueInput !== originalDay) {
        // Noon local time, converted to UTC: midnight-over-UTC lands on the previous day for
        // anyone west of Greenwich.
        patch.duedate = dueInput ? new Date(`${dueInput}T12:00:00`).toISOString() : "";
      }
      if (!Object.keys(patch).length) {
        closeCard();
        setStatus("No changes");
        return;
      }
      const updated = await api(`/api/boards/${state.board.id}/stacks/${card.stackId}/cards/${card.id}`, {
        method: "PUT",
        body: JSON.stringify(patch),
      });
      // Deck's update response may omit labels; keep the ones already rendered.
      if (!updated.labels) updated.labels = card.labels;
      Object.assign(card, updated);
      state.original = {
        title: card.title,
        description: card.description || "",
        duedate: card.duedate || "",
      };
      render();
      await renderDescription(card.description || "", card.id);
      setDescMode(false);
      closeCard();
      setStatus("Saved");
    } catch (err) {
      setStatus(err.message, true);
    }
  }

  async function archiveCard() {
    const card = state.editing;
    if (!card) return;
    try {
      await api(`/api/boards/${state.board.id}/stacks/${card.stackId}/cards/${card.id}/archive`, {
        method: "POST",
        body: JSON.stringify({}),
      });
      const stack = state.stacks.find((s) => s.id === card.stackId);
      if (stack) stack.cards = stack.cards.filter((c) => c.id !== card.id);
      render();
      closeCard();
      setStatus("Archived");
    } catch (err) {
      setStatus(err.message, true);
    }
  }

  async function loadComments(cardId) {
    const box = $("comments");
    box.replaceChildren(el("div", "empty", "Loading…"));
    try {
      const comments = await api(`/api/cards/${cardId}/comments`);
      if (state.editing?.id !== cardId) return;
      box.replaceChildren();
      if (!comments.length) box.appendChild(el("div", "empty", "No comments yet"));
      for (const c of comments) {
        const node = el("div", "comment");
        node.appendChild(el("div", "who", `${c.actorId || "someone"} · ${formatTime(c.creationDateTime)}`));
        node.appendChild(el("div", "msg", c.message));
        box.appendChild(node);
      }
    } catch (err) {
      box.replaceChildren(el("div", "empty", err.message));
    }
  }

  async function addComment() {
    const card = state.editing;
    const box = $("commentBox");
    const message = box.value.trim();
    if (!card || !message) return;
    try {
      await api(`/api/cards/${card.id}/comments`, {
        method: "POST",
        body: JSON.stringify({ message }),
      });
      box.value = "";
      loadComments(card.id);
      setStatus("Commented");
    } catch (err) {
      setStatus(err.message, true);
    }
  }

  function formatTime(value) {
    if (!value) return "";
    const d = new Date(value);
    return Number.isNaN(d.getTime()) ? "" : d.toLocaleString();
  }

  /* ---------- theme ---------- */

  const THEME_KEY = "deckbridge-theme";
  const themeSelect = $("themeSelect");
  if (themeSelect) {
    themeSelect.value = document.documentElement.dataset.theme || "midnight";
    themeSelect.addEventListener("change", (e) => {
      const value = e.target.value;
      document.documentElement.dataset.theme = value;
      try { localStorage.setItem(THEME_KEY, value); } catch (_) {}
    });
  }

  /* ---------- wiring ---------- */

  $("boardSelect").addEventListener("change", (e) => {
    window.location.href = `/board/${e.target.value}`;
  });

  $("search").addEventListener("input", (e) => {
    state.filter = e.target.value.trim().toLowerCase();
    render();
  });

  $("closeModal").onclick = closeCard;
  $("toggleEdit").onclick = () => {
    const editing = $("cardDescription").classList.contains("hidden");
    if (editing) {
      setDescMode(true);
    } else {
      renderDescription($("cardDescription").value, state.editing?.id);
      setDescMode(false);
    }
  };
  $("saveCard").onclick = saveCard;
  $("archiveCard").onclick = archiveCard;
  $("addComment").onclick = addComment;

  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && !modal.classList.contains("hidden")) closeCard();
    if ((e.metaKey || e.ctrlKey) && e.key === "s" && !modal.classList.contains("hidden")) {
      e.preventDefault();
      saveCard();
    }
  });

  modal.addEventListener("click", (e) => {
    if (e.target === modal) closeCard();
  });

  render();
})();
