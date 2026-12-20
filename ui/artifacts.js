(function () {
  "use strict";
  const B = window.MonoBridge;
  const el = B.el;
  let items = [];
  let selected = null;
  let filterText = "";

  const heading = document.getElementById("heading");
  const refreshBtn = document.getElementById("refreshBtn");
  const filterInput = document.getElementById("filterInput");
  const listEl = document.getElementById("list");
  const detailEl = document.getElementById("detail");

  function artifactHandle(art) {
    if (art.blob_handle) return art.blob_handle;
    if (art.source_path) return "ws/" + B.actorKey() + "/" + art.source_path;
    return "ws/" + B.actorKey() + "/.artifacts/" + art.id + ".json";
  }

  function updateLabels() {
    heading.textContent = B.t("artifacts");
    refreshBtn.textContent = B.t("refresh");
    filterInput.placeholder = B.t("searchPlaceholder");
  }

  function renderDetail() {
    detailEl.replaceChildren();
    if (!selected) {
      detailEl.hidden = true;
      return;
    }
    detailEl.hidden = false;
    const area = el("textarea", { placeholder: B.t("editHint") });
    area.value = selected.content || "";
    const saveBtn = el("button", {
      type: "button",
      className: "primary",
      text: B.t("saveVersion"),
      onClick: function () {
        B.invoke("artifact.version", { id: selected.id, content: area.value })
          .then(function () { return load(); })
          .catch(showError);
      }
    });
    const previewBtn = el("button", {
      type: "button",
      text: B.t("preview"),
      onClick: function () {
        const handle = artifactHandle(selected);
        B.preview({
          name: selected.title || selected.id,
          mime: selected.mime_type || "text/plain",
          streamUrl: B.blobUrl(handle),
          text: area.value
        });
      }
    });
    detailEl.appendChild(el("div", { className: "title", text: selected.title }));
    detailEl.appendChild(area);
    detailEl.appendChild(el("div", { className: "actions" }, [previewBtn, saveBtn]));
  }

  function showError(err) {
    listEl.replaceChildren(el("div", { className: "error", text: err.message || B.t("errorGeneric") }));
  }

  function render() {
    updateLabels();
    const q = filterText.trim().toLowerCase();
    const visible = items.filter(function (art) {
      if (!q) return true;
      return String(art.title || "").toLowerCase().includes(q) ||
        String(art.kind || "").toLowerCase().includes(q);
    });
    if (visible.length === 0) {
      listEl.replaceChildren(el("div", { className: "empty", text: B.t("emptyArtifacts") }));
      renderDetail();
      return;
    }
    const nodes = visible.map(function (art) {
      const handle = artifactHandle(art);
      const label = art.title || art.id;
      return el("div", { className: "card" }, [
        el("div", {
          className: "card-main clickable",
          onClick: function () {
            B.invoke("artifact.get", { id: art.id }).then(function (res) {
              selected = res.artifact || res;
              renderDetail();
            }).catch(showError);
          }
        }, [
          el("div", { className: "title", text: label }),
          el("div", { className: "meta" }, [
            el("span", { className: "badge", text: art.kind || "text" }),
            art.pinned ? el("span", { className: "badge", text: B.t("pinned") }) : null
          ])
        ]),
        el("div", { className: "actions" }, [
          el("button", {
            type: "button",
            text: B.t("attach"),
            onClick: function () {
              B.insertRef({ label: label, kind: "artifact", value: handle });
            }
          }),
          el("button", {
            type: "button",
            text: art.pinned ? B.t("unpin") : B.t("pin"),
            onClick: function () {
              B.invoke("artifact.pin", { id: art.id, pinned: !art.pinned }).then(load).catch(showError);
            }
          }),
          el("button", {
            type: "button",
            text: B.t("rename"),
            onClick: function () {
              const next = window.prompt(B.t("renamePrompt"), art.title || "");
              if (!next || !next.trim()) return;
              B.invoke("artifact.rename", { id: art.id, title: next.trim() }).then(load).catch(showError);
            }
          }),
          el("button", {
            type: "button",
            text: B.t("download"),
            onClick: function () { B.downloadHandle(handle, label); }
          }),
          el("button", {
            type: "button",
            className: "danger",
            text: B.t("delete"),
            onClick: function () {
              if (!window.confirm(B.t("confirmDelete"))) return;
              B.invoke("artifact.delete", { id: art.id }).then(function () {
                if (selected && selected.id === art.id) selected = null;
                return load();
              }).catch(showError);
            }
          })
        ])
      ]);
    });
    listEl.replaceChildren.apply(listEl, nodes);
    renderDetail();
  }

  function load() {
    const ctx = B.getContext();
    const args = {};
    if (ctx.soul_id) args.soul_id = ctx.soul_id;
    if (ctx.session_place) args.place = ctx.session_place;
    listEl.replaceChildren(el("div", { className: "empty", text: B.t("loading") }));
    return B.invoke("artifact.list", args).then(function (res) {
      items = (res && Array.isArray(res.artifacts)) ? res.artifacts : [];
      render();
    }).catch(showError);
  }

  refreshBtn.addEventListener("click", load);
  filterInput.addEventListener("input", function () {
    filterText = filterInput.value;
    render();
  });
  B.onContext(function () { load(); });
  B.onEvent(function (ev) {
    if (ev.name === "session.deleted" || ev.name.startsWith("artifact.")) load();
  });
  updateLabels();
})();
