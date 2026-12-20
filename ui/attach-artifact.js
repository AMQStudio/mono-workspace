(function () {
  "use strict";
  const B = window.MonoBridge;
  const el = B.el;
  const heading = document.getElementById("heading");
  const refreshBtn = document.getElementById("refreshBtn");
  const hint = document.getElementById("hint");
  const listEl = document.getElementById("list");

  function artifactHandle(art) {
    if (art.blob_handle) return art.blob_handle;
    if (art.source_path) return "ws/" + B.actorKey() + "/" + art.source_path;
    return "ws/" + B.actorKey() + "/.artifacts/" + art.id + ".json";
  }

  function updateLabels() {
    heading.textContent = B.t("attachArtifact");
    refreshBtn.textContent = B.t("refresh");
    hint.textContent = B.t("selectToAttach");
  }

  function render(items) {
    updateLabels();
    if (items.length === 0) {
      listEl.replaceChildren(el("div", { className: "empty", text: B.t("emptyArtifacts") }));
      return;
    }
    const nodes = items.map(function (art) {
      const label = art.title || art.id;
      const handle = artifactHandle(art);
      return el("div", { className: "row" }, [
        el("div", { className: "row-main" }, [
          el("div", { className: "title", text: label }),
          el("div", { className: "meta", text: art.kind || "text" })
        ]),
        el("button", {
          type: "button",
          className: "primary",
          text: B.t("attach"),
          onClick: function () {
            B.insertRef({ label: label, kind: "artifact", value: handle });
          }
        })
      ]);
    });
    listEl.replaceChildren.apply(listEl, nodes);
  }

  function load() {
    const ctx = B.getContext();
    const args = {};
    if (ctx.soul_id) args.soul_id = ctx.soul_id;
    if (ctx.session_place) args.place = ctx.session_place;
    listEl.replaceChildren(el("div", { className: "empty", text: B.t("loading") }));
    B.invoke("artifact.list", args).then(function (res) {
      render((res && Array.isArray(res.artifacts)) ? res.artifacts : []);
    }).catch(function (err) {
      listEl.replaceChildren(el("div", { className: "error", text: err.message || B.t("errorGeneric") }));
    });
  }

  refreshBtn.addEventListener("click", load);
  B.onContext(function () { load(); });
  updateLabels();
})();
