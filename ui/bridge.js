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
      yes: "Yes",
      no: "No",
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
      yes: "Ya",
      no: "Tidak",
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
  let pinnedOrigin = null;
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

  function applyThemeMessage(msg) {
    const next =
      (typeof msg.theme === "string" && msg.theme) ||
      (msg.payload && typeof msg.payload.theme === "string" && msg.payload.theme) ||
      (typeof msg.mode === "string" && msg.mode) ||
      (msg.dark === true ? "dark" : msg.dark === false ? "light" : "");
    if (!next) return;
    ctx.theme = next;
    applyTheme(next);
  }

  function normalizeContext(raw) {
    if (!raw || typeof raw !== "object") return;
    if (raw.soul_id !== undefined) ctx.soul_id = String(raw.soul_id || "");
    if (raw.session_place !== undefined) ctx.session_place = String(raw.session_place || "");
    if (raw.locale !== undefined) ctx.locale = String(raw.locale || "en");
    if (raw.theme !== undefined) ctx.theme = String(raw.theme || "light");
    if (raw.part !== undefined) ctx.part = raw.part;
    if (!ctx.locale) ctx.locale = "en";
    applyTheme(ctx.theme);
  }

  window.addEventListener("message", function (event) {
    if (event.source !== window.parent) return;
    const msg = event.data;
    if (!msg || typeof msg !== "object" || typeof msg.type !== "string") return;

    // Under sandbox without allow-same-origin and referrerPolicy="no-referrer",
    // pin the host origin from the first mono:theme or mono:context message.
    if (pinnedOrigin === null) {
      if (msg.type !== "mono:theme" && msg.type !== "mono:context") return;
      if (typeof event.origin !== "string" || !event.origin) return;
      pinnedOrigin = event.origin;
    } else if (event.origin !== pinnedOrigin) {
      return;
    }

    if (msg.type === "mono:theme") {
      applyThemeMessage(msg);
      return;
    }

    if (msg.type === "mono:context") {
      normalizeContext(msg);
      contextListeners.forEach(function (cb) { cb(ctx); });
      return;
    }

    if (msg.type === "mono:invoke_result") {
      const id = msg.reqId;
      const entry = pending.get(id);
      if (!entry) return;
      pending.delete(id);
      if (msg.ok === false || msg.error) {
        const message = (msg.error && msg.error.message) || msg.error || t("errorGeneric");
        entry.reject(new Error(String(message)));
      } else {
        entry.resolve(msg.result);
      }
      return;
    }

    if (msg.type === "mono:event") {
      const ev = {
        name: msg.event || "",
        payload: msg.payload || {}
      };
      eventListeners.forEach(function (cb) { cb(ev); });
    }
  });

  function postToHost(msg) {
    if (pinnedOrigin === null) return false;
    window.parent.postMessage(msg, pinnedOrigin);
    return true;
  }

  function invoke(capability, payload) {
    const reqId = "ws-ui-" + Date.now() + "-" + (seq++);
    return new Promise(function (resolve, reject) {
      if (pinnedOrigin === null) {
        reject(new Error("Host origin not pinned yet."));
        return;
      }
      pending.set(reqId, { resolve: resolve, reject: reject });
      postToHost({
        type: "mono:invoke",
        reqId: reqId,
        capability: capability,
        payload: payload || {}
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
    openPanel: function (panelId) {
      postToHost({ type: "mono:open_panel", panelId: panelId });
    },
    insertRef: function (ref) {
      postToHost({ type: "mono:insert_ref", ref: ref });
    },
    preview: function (preview) {
      postToHost({ type: "mono:preview", preview: preview });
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
