(() => {
  const STORAGE_KEY = "watchr_pwa_session_v1";
  const PLAYER_KEY = "watchr_pwa_ios_player";

  let session = loadSession();
  let accessToken = null;
  let isRegister = false;
  let sharedAddons = [];
  let ws = null;
  let partyRoom = null;
  let activeStreamUrl = null;
  let activeMedia = null;
  let lastProgressPush = 0;
  let resumeAfterOffline = null;

  const $ = (id) => document.getElementById(id);

  function loadSession() {
    try {
      const parsed = JSON.parse(localStorage.getItem(STORAGE_KEY) || "null");
      if (!parsed || typeof parsed !== "object") return null;
      return {
        refresh_token: parsed.refresh_token || null,
        username: parsed.username || "",
        friend_code: parsed.friend_code || "",
      };
    } catch {
      return null;
    }
  }

  function saveSession(next) {
    if (next) {
      if (next.access_token) accessToken = next.access_token;
      session = {
        refresh_token: next.refresh_token || session?.refresh_token || null,
        username: next.username ?? session?.username ?? "",
        friend_code: next.friend_code ?? session?.friend_code ?? "",
      };
      // Keep access_token strictly in memory; persist only refresh_token + display metadata.
      localStorage.setItem(STORAGE_KEY, JSON.stringify(session));
    } else {
      accessToken = null;
      session = null;
      localStorage.removeItem(STORAGE_KEY);
    }
  }

  async function api(path, opts = {}, retry = true) {
    if (!accessToken && session?.refresh_token && retry && !path.startsWith("/api/auth/")) {
      const ok = await refreshToken();
      if (!ok) throw new Error("Session expirée");
    }
    const headers = Object.assign({ "Content-Type": "application/json" }, opts.headers || {});
    if (accessToken) headers.Authorization = `Bearer ${accessToken}`;
    const res = await fetch(path, { ...opts, headers });
    if (res.status === 401 && retry && session?.refresh_token) {
      const ok = await refreshToken();
      if (ok) return api(path, opts, false);
    }
    const text = await res.text();
    const data = text ? JSON.parse(text) : null;
    if (!res.ok) {
      const err = new Error(data?.message || `Erreur ${res.status}`);
      err.code = data?.error;
      throw err;
    }
    return data;
  }

  async function refreshToken() {
    try {
      const res = await fetch("/api/auth/refresh", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ refresh_token: session.refresh_token }),
      });
      if (!res.ok) {
        saveSession(null);
        renderAuthState();
        return false;
      }
      const tokens = await res.json();
      saveSession({ ...session, ...tokens });
      return true;
    } catch {
      return false;
    }
  }

  function showView(name) {
    for (const id of ["auth", "library", "discover", "detail", "party", "account"]) {
      $(`view-${id}`).hidden = id !== name;
    }
    document.querySelectorAll(".tab").forEach((b) => {
      b.classList.toggle("active", b.dataset.view === name);
    });
  }

  function renderAuthState() {
    const authed = Boolean(accessToken || session?.refresh_token);
    $("nav-tabs").hidden = !authed;
    if (!authed) {
      showView("auth");
      if (ws) { ws.close(); ws = null; }
      return;
    }
    $("account-info").textContent = `${session?.username || ""} · ${session?.friend_code || ""}`;
    $("ios-player").value = localStorage.getItem(PLAYER_KEY) || "infuse";
    showView("library");
    loadAll();
  }

  async function loadAll() {
    try {
      if (!accessToken && session?.refresh_token) {
        const ok = await refreshToken();
        if (!ok) return;
      }
      await Promise.all([loadSync(), loadAddons(), loadFriends()]);
      connectWs();
    } catch (e) {
      console.error(e);
    }
  }

  async function loadSync() {
    let cursor = 0;
    const history = [];
    const watchlist = [];
    for (let i = 0; i < 20; i++) {
      const page = await api(`/api/sync/pull?since=${cursor}&limit=500`);
      history.push(...(page.history || []));
      watchlist.push(...(page.watchlist || []));
      cursor = page.cursor || cursor;
      if (!page.has_more) break;
    }
    renderGrid("continue-list", history.filter((h) => !h.deleted && !h.watched && !h.dismissed));
    renderGrid("watchlist-list", watchlist.filter((w) => !w.deleted));
  }

  function safeHttpUrl(raw) {
    if (typeof raw !== "string" || !raw.trim()) return null;
    try {
      const parsed = new URL(raw.trim());
      if (parsed.protocol === "http:" || parsed.protocol === "https:") {
        return parsed.href;
      }
      return null;
    } catch {
      return null;
    }
  }

  function renderGrid(containerId, items) {
    const el = $(containerId);
    el.innerHTML = "";
    if (!items.length) {
      const empty = document.createElement("p");
      empty.className = "muted";
      empty.textContent = "Aucun élément pour le moment.";
      el.appendChild(empty);
      return;
    }
    for (const item of items.slice(0, 60)) {
      const card = document.createElement("button");
      card.type = "button";
      card.className = "media-card";
      const safePoster = safeHttpUrl(item.poster);
      if (safePoster) {
        const img = document.createElement("img");
        img.src = safePoster;
        img.alt = item.name || item.title || "";
        img.loading = "lazy";
        card.appendChild(img);
      }
      const meta = document.createElement("div");
      meta.className = "meta";
      const t = document.createElement("div");
      t.className = "title";
      t.textContent = item.name || item.title || item.media_id || item.id;
      const sub = document.createElement("div");
      sub.className = "sub";
      sub.textContent = item.season ? `S${item.season}E${item.episode || 1}` : (item.media_type || item.type || "");
      meta.appendChild(t);
      meta.appendChild(sub);
      card.appendChild(meta);
      card.addEventListener("click", () => openDetail({
        id: item.media_id || item.id,
        type: item.media_type || item.type || "movie",
        title: item.name || item.title || item.media_id,
        season: item.season,
        episode: item.episode,
      }));
      el.appendChild(card);
    }
  }

  async function loadAddons() {
    sharedAddons = [];
    try {
      const shared = await api("/api/shared-addons");
      if (shared?.data) {
        sharedAddons = JSON.parse(shared.data);
      }
    } catch {}
    try {
      const aio = await api("/api/me/aiostreams");
      if (aio?.manifest_url) {
        const res = await fetch(aio.manifest_url);
        if (res.ok) {
          const manifest = await res.json();
          const baseUrl = aio.manifest_url.replace(/\/manifest\.json$/i, "");
          sharedAddons.unshift({ id: manifest.id || "aiostreams", baseUrl, manifest, enabled: true });
        }
      }
    } catch {}
  }

  async function searchCatalogs(query) {
    $("discover-status").textContent = "Recherche en cours…";
    const typeFilter = $("search-type")?.value || "all";
    const results = [];
    const seen = new Set();
    for (const addon of sharedAddons) {
      if (addon.enabled === false) continue;
      const base = addon.baseUrl || (addon.manifestUrl || "").replace(/\/manifest\.json$/i, "");
      const catalogs = addon.manifest?.catalogs || [];
      for (const cat of catalogs.slice(0, 3)) {
        if (typeFilter !== "all" && cat.type !== typeFilter) continue;
        const supportsSearch = (cat.extra || []).some((e) => e.name === "search") || (cat.extraSupported || []).includes("search");
        if (!supportsSearch) continue;
        try {
          const url = `${base}/catalog/${encodeURIComponent(cat.type)}/${encodeURIComponent(cat.id)}/search=${encodeURIComponent(query)}.json`;
          const res = await fetch(url);
          if (!res.ok) continue;
          const json = await res.json();
          for (const m of json.metas || []) {
            const k = `${m.type}:${m.id}`;
            if (!seen.has(k)) {
              seen.add(k);
              results.push(m);
            }
          }
        } catch {}
      }
    }
    $("discover-status").textContent = `${results.length} résultat(s)`;
    renderGrid("search-results", results);
  }

  async function openDetail(media) {
    showView("detail");
    $("detail-title").textContent = media.title || media.id;
    $("detail-sub").textContent = "Chargement des sources…";
    $("streams-list").innerHTML = "";
    const video = $("hls-player");
    video.hidden = true;
    video.pause();
    activeStreamUrl = null;
    activeMedia = media;
    lastProgressPush = 0;
    resumeAfterOffline = null;

    const videoId = media.season && media.episode ? `${media.id}:${media.season}:${media.episode}` : media.id;
    const streams = [];
    for (const addon of sharedAddons) {
      if (addon.enabled === false) continue;
      const base = addon.baseUrl || (addon.manifestUrl || "").replace(/\/manifest\.json$/i, "");
      try {
        const url = `${base}/stream/${encodeURIComponent(media.type)}/${encodeURIComponent(videoId)}.json`;
        const res = await fetch(url);
        if (!res.ok) continue;
        const json = await res.json();
        for (const s of json.streams || []) {
          if (s.url) streams.push({ addon: addon.manifest?.name || addon.id, ...s });
        }
      } catch {}
    }

    $("detail-sub").textContent = `${streams.length} source(s) trouvée(s)`;
    const list = $("streams-list");
    for (const s of streams) {
      const row = document.createElement("div");
      row.className = "stream-item";
      const info = document.createElement("div");
      const title = document.createElement("div");
      title.textContent = s.name || s.addon || "Source";
      const desc = document.createElement("div");
      desc.className = "muted";
      desc.textContent = (s.title || s.description || "").slice(0, 120);
      info.appendChild(title);
      info.appendChild(desc);

      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "btn small primary";
      btn.textContent = "Lire";
      btn.addEventListener("click", () => launchStream(s.url));

      row.appendChild(info);
      row.appendChild(btn);
      list.appendChild(row);
    }
  }

  function launchStream(url) {
    const safeUrl = safeHttpUrl(url);
    if (!safeUrl) {
      $("detail-sub").textContent = "URL de flux refusée (seuls http/https sont autorisés).";
      return;
    }
    const mode = localStorage.getItem(PLAYER_KEY) || "infuse";
    if (mode === "infuse") {
      window.location.href = `infuse://x-callback-url/play?url=${encodeURIComponent(safeUrl)}`;
    } else if (mode === "vlc") {
      window.location.href = `vlc://${safeUrl}`;
    } else if (mode === "outplayer") {
      window.location.href = `outplayer://${safeUrl}`;
    } else {
      const video = $("hls-player");
      activeStreamUrl = safeUrl;
      resumeAfterOffline = null;
      video.src = safeUrl;
      video.hidden = false;
      video.play().catch(() => {});
    }
  }

  async function loadFriends() {
    const friends = await api("/api/friends");
    const box = $("friends-list");
    box.innerHTML = "";
    if (!friends.length) {
      box.textContent = "Aucun ami pour le moment.";
      return;
    }
    for (const f of friends) {
      const row = document.createElement("div");
      row.className = "stream-item";
      const name = document.createElement("span");
      name.textContent = `${f.username} (${f.online ? "En ligne" : "Hors ligne"})`;
      row.appendChild(name);
      box.appendChild(row);
    }
  }

  function renderPartyMembers(room) {
    const box = $("party-members");
    if (!box) return;
    box.innerHTML = "";
    const list = room?.participants || [];
    box.hidden = !list.length;
    for (const m of list) {
      const row = document.createElement("div");
      row.className = "stream-item";
      const name = document.createElement("span");
      name.textContent = m.username + (m.is_host ? " · hôte" : "");
      const state = document.createElement("span");
      state.className = "muted";
      state.textContent = m.status === "buffering" ? "Chargement…" : "Prêt";
      row.appendChild(name);
      row.appendChild(state);
      box.appendChild(row);
    }
  }

  function connectWs() {
    if (ws || !accessToken) return;
    const proto = location.protocol === "https:" ? "wss:" : "ws:";
    ws = new WebSocket(`${proto}//${location.host}/ws`);
    ws.onopen = () => {
      ws.send(JSON.stringify({ type: "auth", data: { access_token: accessToken } }));
    };
    ws.onmessage = (ev) => {
      try {
        const msg = JSON.parse(ev.data);
        if (msg.type === "room:state") {
          partyRoom = msg.data;
          $("party-status").textContent = `Salon ${partyRoom.code} — ${partyRoom.media?.name || ""} (${partyRoom.participants?.length || 0} membre(s))`;
          renderPartyMembers(partyRoom);
          $("party-controls").hidden = false;
          $("party-chat-log").hidden = false;
          $("party-chat-form").hidden = false;
        } else if (msg.type === "room:left") {
          partyRoom = null;
          $("party-status").textContent = "Non connecté à une séance.";
          renderPartyMembers(null);
          $("party-controls").hidden = true;
          $("party-chat-log").hidden = true;
          $("party-chat-form").hidden = true;
        } else if (msg.type === "room:chat") {
          const line = document.createElement("div");
          line.textContent = `${msg.data.username}: ${msg.data.text}`;
          $("party-chat-log").appendChild(line);
        }
      } catch {}
    };
    ws.onclose = () => { ws = null; };
  }

  document.querySelectorAll(".tab").forEach((b) => {
    b.addEventListener("click", () => showView(b.dataset.view));
  });
  $("mode-login").addEventListener("click", () => {
    isRegister = false;
    $("auth-submit").textContent = "Se connecter";
    $("auth-invite").hidden = true;
  });
  $("mode-register").addEventListener("click", () => {
    isRegister = true;
    $("auth-submit").textContent = "Créer mon compte";
    $("auth-invite").hidden = false;
  });

  $("auth-form").addEventListener("submit", async (e) => {
    e.preventDefault();
    $("auth-error").hidden = true;
    try {
      const endpoint = isRegister ? "/api/auth/register" : "/api/auth/login";
      const payload = { username: $("auth-user").value, password: $("auth-pass").value };
      if (isRegister) {
        const inv = $("auth-invite").value.trim();
        if (inv) payload.invite_code = inv;
      } else {
        const totp = $("auth-totp").value.trim();
        if (totp) payload.totp_code = totp;
      }
      const data = await api(endpoint, {
        method: "POST",
        body: JSON.stringify(payload),
      }, false);
      saveSession({
        ...data.tokens,
        username: data.user.username,
        friend_code: data.user.friend_code,
      });
      renderAuthState();
    } catch (err) {
      if (err.code === "totp_required") {
        $("auth-totp").hidden = false;
        $("auth-totp").focus();
        $("auth-error").textContent = "Saisis le code à 6 chiffres de ton application d'authentification.";
      } else {
        $("auth-error").textContent = err.message;
      }
      $("auth-error").hidden = false;
    }
  });

  $("btn-sync").addEventListener("click", loadSync);
  $("btn-back").addEventListener("click", () => showView("library"));
  $("search-form").addEventListener("submit", (e) => {
    e.preventDefault();
    const q = $("search-input").value.trim();
    if (q) searchCatalogs(q);
  });
  $("ios-player").addEventListener("change", (e) => {
    localStorage.setItem(PLAYER_KEY, e.target.value);
  });
  $("btn-logout").addEventListener("click", async () => {
    if (session?.refresh_token) {
      await fetch("/api/auth/logout", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ refresh_token: session.refresh_token }),
      }).catch(() => {});
    }
    saveSession(null);
    renderAuthState();
  });

  $("party-join-form").addEventListener("submit", (e) => {
    e.preventDefault();
    const code = $("party-code").value.trim().toUpperCase();
    if (ws && code) ws.send(JSON.stringify({ type: "room:join", data: { code } }));
  });
  $("party-play").addEventListener("click", () => ws?.send(JSON.stringify({ type: "player:play", data: { position_secs: 0 } })));
  $("party-pause").addEventListener("click", () => ws?.send(JSON.stringify({ type: "player:pause", data: { position_secs: 0 } })));
  $("party-leave").addEventListener("click", () => ws?.send(JSON.stringify({ type: "room:leave" })));
  $("party-chat-form").addEventListener("submit", (e) => {
    e.preventDefault();
    const text = $("party-chat-input").value.trim();
    if (ws && text) {
      ws.send(JSON.stringify({ type: "room:chat", data: { text } }));
      $("party-chat-input").value = "";
    }
  });

  const hlsVideo = $("hls-player");
  function rememberOfflinePosition() {
    if (!hlsVideo.hidden && activeStreamUrl && hlsVideo.currentTime > 0) {
      resumeAfterOffline = hlsVideo.currentTime;
    }
  }
  hlsVideo.addEventListener("error", rememberOfflinePosition);
  hlsVideo.addEventListener("stalled", rememberOfflinePosition);
  async function pushVideoProgress(force = false) {
    if (!activeMedia || hlsVideo.hidden || !Number.isFinite(hlsVideo.currentTime) || hlsVideo.currentTime <= 2) return;
    const now = Date.now();
    if (!force && now - lastProgressPush < 15000) return;
    lastProgressPush = now;
    const dur = Number.isFinite(hlsVideo.duration) ? hlsVideo.duration : 0;
    const key = activeMedia.season && activeMedia.episode
      ? `${activeMedia.type}:${activeMedia.id}:${activeMedia.season}:${activeMedia.episode}`
      : `${activeMedia.type}:${activeMedia.id}`;
    try {
      await api("/api/sync/push", {
        method: "POST",
        body: JSON.stringify({
          history: [{
            item_key: key,
            media_id: activeMedia.id,
            media_type: activeMedia.type || "movie",
            season: activeMedia.season ?? null,
            episode: activeMedia.episode ?? null,
            name: activeMedia.title || activeMedia.id,
            position_secs: hlsVideo.currentTime,
            duration_secs: dur,
            watched: dur > 30 && hlsVideo.currentTime / dur >= 0.9,
            dismissed: false,
            deleted: false,
            updated_at: now,
          }],
        }),
      });
    } catch {}
  }
  hlsVideo.addEventListener("timeupdate", () => { pushVideoProgress(false); });
  hlsVideo.addEventListener("pause", () => { pushVideoProgress(true); });
  hlsVideo.addEventListener("ended", () => { pushVideoProgress(true); });
  window.addEventListener("online", () => {
    if (hlsVideo.hidden || !activeStreamUrl || resumeAfterOffline === null) return;
    const targetTime = resumeAfterOffline;
    resumeAfterOffline = null;
    const onReady = () => {
      hlsVideo.removeEventListener("loadedmetadata", onReady);
      if (Number.isFinite(targetTime) && targetTime > 0) {
        try { hlsVideo.currentTime = targetTime; } catch {}
      }
      hlsVideo.play().catch(() => {});
    };
    hlsVideo.addEventListener("loadedmetadata", onReady);
    hlsVideo.src = activeStreamUrl;
    hlsVideo.load();
  });

  if ("serviceWorker" in navigator) {
    navigator.serviceWorker.register("/app/sw.js").catch(() => {});
  }
  renderAuthState();
})();
