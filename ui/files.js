(function () {
  "use strict";
  const B = window.MonoBridge;
  const el = B.el;
  let currentPath = "";
  let entries = [];
  let editingPath = null;
  let confirmDeletePath = null;
  let creatingFolder = false;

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
      onClick: function () {
        currentPath = "";
        editingPath = null;
        confirmDeletePath = null;
        creatingFolder = false;
        load();
      }
    })];
    let acc = "";
    parts.forEach(function (part) {
      acc = acc ? acc + "/" + part : part;
      const target = acc;
      nodes.push(el("span", { text: "/" }));
      nodes.push(el("button", {
        type: "button",
        text: part,
        onClick: function () {
          currentPath = target;
          editingPath = null;
          confirmDeletePath = null;
          creatingFolder = false;
          load();
        }
      }));
    });
    breadcrumbsEl.replaceChildren.apply(breadcrumbsEl, nodes);
  }

  function render() {
    updateLabels();
    renderBreadcrumbs();
    const nodes = [];
    let pendingFocus = null;
    if (creatingFolder) {
      const input = el("input", {
        type: "text",
        className: "inline-input",
        placeholder: B.t("folderNamePrompt"),
        "aria-label": B.t("folderNamePrompt")
      });
      const submitMkdir = function () {
        const name = input.value.trim();
        if (!name) return;
        creatingFolder = false;
        const target = currentPath ? currentPath + "/" + name : name;
        B.invoke("workspace.mkdir", { path: target }).then(load).catch(showError);
      };
      const cancelMkdir = function () {
        creatingFolder = false;
        render();
      };
      input.addEventListener("keydown", function (ev) {
        if (ev.key === "Enter") {
          ev.preventDefault();
          submitMkdir();
        } else if (ev.key === "Escape") {
          ev.preventDefault();
          cancelMkdir();
        }
      });
      nodes.push(el("div", { className: "row editing" }, [
        el("div", { className: "inline-form" }, [
          input,
          el("button", {
            type: "button",
            className: "primary",
            text: B.t("save"),
            onClick: submitMkdir
          }),
          el("button", {
            type: "button",
            text: B.t("cancel"),
            onClick: cancelMkdir
          })
        ])
      ]));
      pendingFocus = input;
    }
    if (entries.length === 0) {
      nodes.push(el("div", { className: "empty", text: B.t("emptyFiles") }));
      listEl.replaceChildren.apply(listEl, nodes);
      if (pendingFocus) pendingFocus.focus();
      return;
    }
    entries.forEach(function (entry) {
      const name = entry.name || entry.path || "";
      const relPath = entry.path || (currentPath ? currentPath + "/" + name : name);
      const isDir = entry.kind === "dir" || entry.is_dir === true;
      const isEditing = editingPath === relPath;
      const isConfirmingDelete = confirmDeletePath === relPath;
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
          editingPath = relPath;
          confirmDeletePath = null;
          creatingFolder = false;
          render();
        }
      }));
      actions.push(el("button", {
        type: "button",
        className: "danger",
        text: B.t("delete"),
        onClick: function () {
          confirmDeletePath = relPath;
          editingPath = null;
          creatingFolder = false;
          render();
        }
      }));

      const rowChildren = [
        el("div", {
          className: isDir ? "row-main clickable" : "row-main",
          onClick: isDir ? function () {
            currentPath = relPath;
            editingPath = null;
            confirmDeletePath = null;
            creatingFolder = false;
            load();
          } : null
        }, [
          el("div", { className: "title", text: (isDir ? "📁 " : "") + name }),
          el("div", { className: "meta", text: isDir ? "dir" : B.formatBytes(entry.size_bytes || entry.size) })
        ]),
        el("div", { className: "actions" }, actions)
      ];
      if (isEditing) {
        const input = el("input", {
          type: "text",
          className: "inline-input",
          placeholder: B.t("renamePrompt"),
          "aria-label": B.t("renamePrompt")
        });
        input.value = name;
        const submitRename = function () {
          const nextName = input.value.trim();
          if (!nextName) return;
          editingPath = null;
          const nextPath = currentPath ? currentPath + "/" + nextName : nextName;
          B.invoke("workspace.rename", { from: relPath, to: nextPath }).then(load).catch(showError);
        };
        const cancelRename = function () {
          editingPath = null;
          render();
        };
        input.addEventListener("keydown", function (ev) {
          if (ev.key === "Enter") {
            ev.preventDefault();
            submitRename();
          } else if (ev.key === "Escape") {
            ev.preventDefault();
            cancelRename();
          }
        });
        rowChildren.push(el("div", { className: "inline-form" }, [
          input,
          el("button", {
            type: "button",
            className: "primary",
            text: B.t("save"),
            onClick: submitRename
          }),
          el("button", {
            type: "button",
            text: B.t("cancel"),
            onClick: cancelRename
          })
        ]));
        pendingFocus = input;
      } else if (isConfirmingDelete) {
        const cancelDelete = function () {
          confirmDeletePath = null;
          render();
        };
        const confirmDelete = function () {
          confirmDeletePath = null;
          B.invoke("workspace.delete", { path: relPath, recursive: isDir }).then(load).catch(showError);
        };
        const noBtn = el("button", {
          type: "button",
          text: B.t("no"),
          onClick: cancelDelete
        });
        const confirmRow = el("div", { className: "inline-form", role: "group", "aria-label": B.t("confirmDelete") }, [
          el("span", { className: "inline-label danger", text: B.t("confirmDelete") }),
          el("button", {
            type: "button",
            className: "danger",
            text: B.t("yes"),
            onClick: confirmDelete
          }),
          noBtn
        ]);
        confirmRow.addEventListener("keydown", function (ev) {
          if (ev.key === "Escape") {
            ev.preventDefault();
            cancelDelete();
          }
        });
        rowChildren.push(confirmRow);
        pendingFocus = noBtn;
      }

      nodes.push(el("div", { className: (isEditing || isConfirmingDelete) ? "row editing" : "row" }, rowChildren));
    });
    listEl.replaceChildren.apply(listEl, nodes);
    if (pendingFocus) {
      pendingFocus.focus();
      if (typeof pendingFocus.select === "function") pendingFocus.select();
    }
  }

  function load() {
    listEl.replaceChildren(el("div", { className: "empty", text: B.t("loading") }));
    return B.invoke("workspace.list_dir", { path: currentPath }).then(function (res) {
      entries = (res && Array.isArray(res.entries)) ? res.entries : [];
      render();
    }).catch(showError);
  }

  mkdirBtn.addEventListener("click", function () {
    creatingFolder = true;
    editingPath = null;
    confirmDeletePath = null;
    render();
  });
  refreshBtn.addEventListener("click", load);
  B.onContext(function () { load(); });
  updateLabels();
})();
