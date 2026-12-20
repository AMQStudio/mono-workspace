(function () {
  "use strict";

  const I18N = {
    en: {
      artifacts: "Artifacts",
      files: "Files",
      attachArtifact: "Attach Artifact",
      refresh: "Refresh",
      preview: "Preview",
      openInArtifacts: "Open in Artifacts",
      download: "Download",
      attach: "Attach",
      pin: "Pin",
      unpin: "Unpin",
      rename: "Rename",
      delete: "Delete",
      save: "Save",
      cancel: "Cancel",
      newFolder: "New folder",
      folderNamePrompt: "Folder name:",
      renamePrompt: "New name:",
      confirmDelete: "Delete this item?",
      emptyArtifacts: "No artifacts in this session yet.",
      emptyFiles: "This folder is empty.",
      loading: "Loading...",
      root: "Root",
      back: "Back",
      pinned: "Pinned",
      version: "Version",
      saveVersion: "Save new version",
      editHint: "Edit artifact content...",
      searchPlaceholder: "Filter...",
      errorGeneric: "Request failed.",
      selectToAttach: "Select an artifact to attach to your message.",
      attached: "Attached",
      open: "Open"
    },
    id: {
      artifacts: "Artefak",
      files: "Berkas",
      attachArtifact: "Lampirkan Artefak",
      refresh: "Muat ulang",
      preview: "Pratinjau",
      openInArtifacts: "Buka di Artefak",
      download: "Unduh",
      attach: "Lampirkan",
      pin: "Sematkan",
      unpin: "Lepas sematan",
      rename: "Ubah nama",
      delete: "Hapus",
      save: "Simpan",
      cancel: "Batal",
      newFolder: "Folder baru",
      folderNamePrompt: "Nama folder:",
      renamePrompt: "Nama baru:",
      confirmDelete: "Hapus item ini?",
      emptyArtifacts: "Belum ada artefak di sesi ini.",
      emptyFiles: "Folder ini kosong.",
      loading: "Memuat...",
      root: "Root",
      back: "Kembali",
      pinned: "Disematkan",
      version: "Versi",
      saveVersion: "Simpan versi baru",
      editHint: "Edit isi artefak...",
      searchPlaceholder: "Saring...",
      errorGeneric: "Permintaan gagal.",
      selectToAttach: "Pilih artefak untuk dilampirkan ke pesan Anda.",
      attached: "Terlampir",
      open: "Buka"
    }
  };

  let seq = 1;
  const pending = new Map();
  const contextListeners = new Set();
  const eventListeners = new Set();
  let ctx = {
    soul_id: "",
    session_place: "",
    locale: "en",
    theme: "light",
    part: null
  };

  function applyTheme(theme) {
    const mode = theme === "dark" ? "dark" : "light";
    if (document.documentElement) {
      document.documentElement.setAttribute("data-theme", mode);
    }
  }

  function normalizeContext(raw) {
    if (!raw || typeof raw !== "object") return;
    ctx = Object.assign({}, ctx, raw);
    if (!ctx.session_place && raw.place) ctx.session_place = String(raw.place);
    if (!ctx.session_place && raw.session_id) ctx.session_place = String(raw.session_id);
    if (!ctx.soul_id && raw.soulId) ctx.soul_id = String(raw.soulId);
    if (!ctx.locale) ctx.locale = "en";
    applyTheme(ctx.theme);
  }

  const HOST_ORIGIN = (function () {
    try {
      const origin =
        (location.ancestorOrigins && location.ancestorOrigins[0]) ||
        (document.referrer ? new URL(document.referrer).origin : "");
      return origin && origin !== "null" ? origin : null;
    } catch (_err) {
      return null;
    }
  })();

  window.addEventListener("message", function (event) {
    // Sonar S2819: only trust messages from the embedding host window and origin.
    if (!HOST_ORIGIN || event.source !== window.parent || event.origin !== HOST_ORIGIN) return;
    const msg = event.data;
    if (!msg || typeof msg !== "object" || typeof msg.type !== "string") return;

    if (msg.type === "mono:context") {
      normalizeContext(msg.payload || msg.context || msg);
      contextListeners.forEach(function (cb) { cb(ctx); });
      return;
    }

    if (msg.type === "mono:invoke_result") {
      const id = msg.request_id || msg.id;
      const entry = pending.get(id);
      if (!entry) return;
      pending.delete(id);
      if (msg.error || msg.ok === false) {
        const message = (msg.error && msg.error.message) || msg.error || t("errorGeneric");
        entry.reject(new Error(String(message)));
      } else {
        entry.resolve(msg.result !== undefined ? msg.result : msg.payload);
      }
      return;
    }

    if (msg.type === "mono:event") {
      const ev = {
        name: msg.event || msg.name || "",
        payload: msg.payload || {}
      };
      eventListeners.forEach(function (cb) { cb(ev); });
    }
  });

  function postToHost(msg) {
    if (!HOST_ORIGIN) return;
    window.parent.postMessage(msg, HOST_ORIGIN);
  }

  function invoke(capability, args) {
    const requestId = "ws-ui-" + Date.now() + "-" + (seq++);
    return new Promise(function (resolve, reject) {
      pending.set(requestId, { resolve: resolve, reject: reject });
      postToHost({
        type: "mono:invoke",
        request_id: requestId,
        capability: capability,
        args: args || {}
      });
    });
  }

  function t(key) {
    const lang = String(ctx.locale || "en").toLowerCase().startsWith("id") ? "id" : "en";
    const dict = I18N[lang] || I18N.en;
    return dict[key] || I18N.en[key] || key;
  }

  function formatBytes(bytes) {
    const n = Number(bytes);
    if (!Number.isFinite(n) || n < 0) return "";
    if (n < 1024) return n + " B";
    if (n < 1024 * 1024) return (n / 1024).toFixed(1) + " KB";
    return (n / (1024 * 1024)).toFixed(1) + " MB";
  }

  function blobUrl(handle) {
    return "/api/plugins/workspace/blob/" + encodeURIComponent(handle);
  }

  function downloadHandle(handle, filename) {
    const a = document.createElement("a");
    a.href = blobUrl(handle);
    if (filename) a.download = filename;
    document.body.appendChild(a);
    a.click();
    a.remove();
  }

  function actorKey() {
    return ctx.soul_id || "default";
  }

  window.MonoBridge = {
    invoke: invoke,
    openPanel: function (panelId, data) {
      postToHost({ type: "mono:open_panel", panel_id: panelId, data: data || {} });
    },
    insertRef: function (ref) {
      postToHost({ type: "mono:insert_ref", ref: ref });
    },
    preview: function (item) {
      postToHost({ type: "mono:preview", item: item });
    },
    blobUrl: blobUrl,
    downloadHandle: downloadHandle,
    actorKey: actorKey,
    formatBytes: formatBytes,
    getContext: function () { return ctx; },
    onContext: function (cb) {
      contextListeners.add(cb);
      if (ctx.soul_id || ctx.session_place || ctx.part) cb(ctx);
      return function () { contextListeners.delete(cb); };
    },
    onEvent: function (cb) {
      eventListeners.add(cb);
      return function () { eventListeners.delete(cb); };
    },
    t: t,
    el: function (tag, attrs, children) {
      const node = document.createElement(tag);
      if (attrs) {
        Object.keys(attrs).forEach(function (k) {
          const v = attrs[k];
          if (k === "className") node.className = v;
          else if (k === "text") node.textContent = v;
          else if (k.startsWith("on") && typeof v === "function") {
            node.addEventListener(k.slice(2).toLowerCase(), v);
          } else if (v !== null && v !== undefined && v !== false) {
            node.setAttribute(k, String(v));
          }
        });
      }
      if (Array.isArray(children)) {
        children.forEach(function (c) {
          if (c) node.appendChild(typeof c === "string" ? document.createTextNode(c) : c);
        });
      }
      return node;
    }
  };
})();
