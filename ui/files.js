(function () {
  "use strict";
  const B = window.MonoBridge;
  const el = B.el;
  let currentPath = "";
  let entries = [];

  const heading = document.getElementById("heading");
  const mkdirBtn = document.getElementById("mkdirBtn");
  const refreshBtn = document.getElementById("refreshBtn");
  const breadcrumbsEl = document.getElementById("breadcrumbs");
  const listEl = document.getElementById("list");

  function updateLabels() {
    heading.textContent = B.t("files");
    mkdirBtn.textContent = B.t("newFolder");
    refreshBtn.textContent = B.t("refresh");
  }

  function showError(err) {
    listEl.replaceChildren(el("div", { className: "error", text: err.message || B.t("errorGeneric") }));
  }

  function renderBreadcrumbs() {
    const parts = currentPath ? currentPath.split("/").filter(Boolean) : [];
    const nodes = [el("button", {
      type: "button",
      text: B.t("root"),
      onClick: function () { currentPath = ""; load(); }
    })];
    let acc = "";
    parts.forEach(function (part) {
      acc = acc ? acc + "/" + part : part;
      const target = acc;
      nodes.push(el("span", { text: "/" }));
      nodes.push(el("button", {
        type: "button",
        text: part,
        onClick: function () { currentPath = target; load(); }
      }));
    });
    breadcrumbsEl.replaceChildren.apply(breadcrumbsEl, nodes);
  }

  function render() {
    updateLabels();
    renderBreadcrumbs();
    if (entries.length === 0) {
      listEl.replaceChildren(el("div", { className: "empty", text: B.t("emptyFiles") }));
      return;
    }
    const nodes = entries.map(function (entry) {
      const name = entry.name || entry.path || "";
      const relPath = entry.path || (currentPath ? currentPath + "/" + name : name);
      const isDir = entry.kind === "dir" || entry.is_dir === true;
      const handle = "ws/" + B.actorKey() + "/" + relPath;
      const actions = [];
      if (!isDir) {
        actions.push(el("button", {
          type: "button",
          text: B.t("preview"),
          onClick: function () {
            B.preview({
              name: name,
              mime: entry.mime || "application/octet-stream",
              streamUrl: B.blobUrl(handle)
            });
          }
        }));
        actions.push(el("button", {
          type: "button",
          text: B.t("attach"),
          onClick: function () {
            B.insertRef({ label: name, kind: "file", value: handle });
          }
        }));
        actions.push(el("button", {
          type: "button",
          text: B.t("download"),
          onClick: function () { B.downloadHandle(handle, name); }
        }));
      }
      actions.push(el("button", {
        type: "button",
        text: B.t("rename"),
        onClick: function () {
          const nextName = window.prompt(B.t("renamePrompt"), name);
          if (!nextName || !nextName.trim()) return;
          const nextPath = currentPath ? currentPath + "/" + nextName.trim() : nextName.trim();
          B.invoke("workspace.rename", { from: relPath, to: nextPath }).then(load).catch(showError);
        }
      }));
      actions.push(el("button", {
        type: "button",
        className: "danger",
        text: B.t("delete"),
        onClick: function () {
          if (!window.confirm(B.t("confirmDelete"))) return;
          B.invoke("workspace.delete", { path: relPath, recursive: isDir }).then(load).catch(showError);
        }
      }));

      return el("div", { className: "row" }, [
        el("div", {
          className: isDir ? "row-main clickable" : "row-main",
          onClick: isDir ? function () { currentPath = relPath; load(); } : null
        }, [
          el("div", { className: "title", text: (isDir ? "📁 " : "") + name }),
          el("div", { className: "meta", text: isDir ? "dir" : B.formatBytes(entry.size_bytes || entry.size) })
        ]),
        el("div", { className: "actions" }, actions)
      ]);
    });
    listEl.replaceChildren.apply(listEl, nodes);
  }

  function load() {
    listEl.replaceChildren(el("div", { className: "empty", text: B.t("loading") }));
    return B.invoke("workspace.list_dir", { path: currentPath }).then(function (res) {
      entries = (res && Array.isArray(res.entries)) ? res.entries : [];
      render();
    }).catch(showError);
  }

  mkdirBtn.addEventListener("click", function () {
    const name = window.prompt(B.t("folderNamePrompt"), "");
    if (!name || !name.trim()) return;
    const target = currentPath ? currentPath + "/" + name.trim() : name.trim();
    B.invoke("workspace.mkdir", { path: target }).then(load).catch(showError);
  });
  refreshBtn.addEventListener("click", load);
  B.onContext(function () { load(); });
  updateLabels();
})();
