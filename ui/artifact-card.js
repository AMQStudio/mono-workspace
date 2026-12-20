(function () {
  "use strict";
  const B = window.MonoBridge;
  const el = B.el;
  const root = document.getElementById("root");

  function render(part) {
    if (!part || typeof part !== "object") {
      root.replaceChildren();
      return;
    }
    const id = part.artifact_id || part.id || "";
    const title = part.title || part.name || id || "Artifact";
    const name = part.name || title;
    const mime = part.mime || part.mime_type || "application/octet-stream";
    const version = part.version != null ? ("v" + part.version) : "";
    const handle = part.blob_handle ||
      (part.source_path ? ("ws/" + B.actorKey() + "/" + part.source_path) : "") ||
      (part.path ? ("ws/" + B.actorKey() + "/" + part.path) : "") ||
      (id ? ("ws/" + B.actorKey() + "/.artifacts/" + id + ".json") : "");
    const streamUrl = handle ? B.blobUrl(handle) : undefined;

    const metaChildren = [
      el("span", { className: "badge", text: mime })
    ];
    if (version) {
      metaChildren.push(el("span", { text: " · " + version }));
    }

    const actions = [
      el("button", {
        type: "button",
        text: B.t("preview"),
        onClick: function () {
          const preview = { name: name, mime: mime };
          if (streamUrl) preview.streamUrl = streamUrl;
          if (typeof part.text === "string") preview.text = part.text;
          B.preview(preview);
        }
      }),
      el("button", {
        type: "button",
        text: B.t("openInArtifacts"),
        onClick: function () {
          B.openPanel("artifacts");
        }
      })
    ];
    if (handle) {
      actions.push(el("button", {
        type: "button",
        text: B.t("download"),
        onClick: function () { B.downloadHandle(handle, name); }
      }));
    }

    const card = el("div", { className: "card" }, [
      el("div", { className: "card-main" }, [
        el("div", { className: "title", text: title }),
        el("div", { className: "meta" }, metaChildren)
      ]),
      el("div", { className: "actions" }, actions)
    ]);
    root.replaceChildren(card);
  }

  B.onContext(function (ctx) {
    render(ctx.part);
  });
  B.onEvent(function (ev) {
    if (ev.name === "part:update") render(ev.payload);
  });
})();
