// Sends files through a link that takes them (decision 41). Each file goes
// in pieces, so a dropped connection picks up where it stopped instead of
// starting again.
"use strict";

(() => {
  const drop = document.querySelector(".drop");
  const list = document.getElementById("sent");
  if (!drop || !list) return;
  const input = document.getElementById("files");
  const errorLine = document.getElementById("send-error");
  const token = drop.dataset.token;
  const folder = drop.dataset.folder || null;
  const piece = Number(drop.dataset.piece) || 8 * 1024 * 1024;
  const base = `/s/${token}/uploads`;
  // A form on another site can't send this header.
  const marked = { "x-accordion-guest": "1" };
  // Files sent at once from this page.
  const AT_ONCE = 2;
  const waiting = [];
  let running = 0;

  const sizeText = (bytes) => {
    const units = ["bytes", "KB", "MB", "GB", "TB"];
    let value = bytes;
    let unit = 0;
    while (value >= 1000 && unit < units.length - 1) {
      value /= 1000;
      unit += 1;
    }
    if (unit === 0) return bytes === 1 ? "1 byte" : `${bytes} bytes`;
    return `${value < 10 ? value.toFixed(1) : Math.round(value)} ${units[unit]}`;
  };

  const showError = (text) => {
    errorLine.textContent = text;
    errorLine.hidden = !text;
  };

  const problem = async (response) => {
    try {
      const body = await response.json();
      if (body && body.error) return body.error;
    } catch {
      // Not the server's own answer, such as a proxy's page.
    }
    return "Something went wrong. Try again.";
  };

  const wait = (ms) => new Promise((done) => setTimeout(done, ms));

  const status = { held: "Waiting for review", saved: "Sent" };

  const row = (name, size) => {
    const item = document.createElement("li");
    const label = document.createElement("span");
    label.className = "name";
    label.textContent = name;
    const detail = document.createElement("span");
    detail.className = "detail";
    detail.textContent = `${sizeText(size)}, Sending`;
    const bar = document.createElement("progress");
    bar.max = Math.max(size, 1);
    bar.value = 0;
    bar.setAttribute("aria-label", `Sending ${name}`);
    item.append(label, detail, bar);
    list.append(item);
    document.getElementById("sent-none")?.remove();
    return { item, detail, bar };
  };

  const finished = (shown, sent) => {
    shown.bar.remove();
    shown.item.dataset.id = sent.id;
    shown.item.querySelector(".name").textContent = sent.name;
    shown.detail.textContent = `${sizeText(sent.size)}, ${status[sent.state] || "Sent"}`;
    if (sent.removable) {
      const remove = document.createElement("button");
      remove.type = "button";
      remove.className = "plain";
      remove.dataset.remove = sent.id;
      remove.setAttribute("aria-label", `Delete ${sent.name}`);
      remove.textContent = "Delete";
      shown.item.append(remove);
    }
  };

  // How much of an upload has arrived, or null if it's gone.
  const arrived = async (id) => {
    try {
      const response = await fetch(`${base}/${id}`, { headers: marked });
      if (!response.ok) return null;
      return (await response.json()).received;
    } catch {
      return undefined;
    }
  };

  const send = async (file) => {
    const shown = row(file.name, file.size);
    const fail = (text) => {
      shown.item.remove();
      showError(`${file.name}: ${text}`);
    };
    let started;
    try {
      started = await fetch(base, {
        method: "POST",
        headers: { ...marked, "content-type": "application/json" },
        body: JSON.stringify({ name: file.name, size: file.size, folder }),
      });
    } catch {
      fail("Couldn't reach the server. Check your connection, then try again.");
      return;
    }
    if (!started.ok) {
      fail(await problem(started));
      return;
    }
    const { id } = await started.json();
    let offset = 0;
    let tries = 0;
    while (offset < file.size) {
      const end = Math.min(offset + piece, file.size);
      let response;
      try {
        response = await fetch(`${base}/${id}`, {
          method: "PATCH",
          headers: { ...marked, "upload-offset": String(offset) },
          body: file.slice(offset, end),
        });
      } catch {
        response = null;
      }
      if (response && response.ok) {
        offset = (await response.json()).received;
        shown.bar.value = offset;
        tries = 0;
        continue;
      }
      if (response && response.status < 500 && response.status !== 409 && response.status !== 429) {
        fail(await problem(response));
        return;
      }
      tries += 1;
      if (tries > 6) {
        fail("The connection kept dropping. Try again later.");
        return;
      }
      await wait(500 * 2 ** tries);
      const now = await arrived(id);
      if (now === null) {
        fail("This file stopped arriving. Send it again.");
        return;
      }
      if (typeof now === "number") offset = now;
    }
    let done;
    try {
      done = await fetch(`${base}/${id}/finish`, { method: "POST", headers: marked });
    } catch {
      fail("Couldn't reach the server. Check your connection, then try again.");
      return;
    }
    if (!done.ok) {
      fail(await problem(done));
      return;
    }
    finished(shown, await done.json());
  };

  const next = () => {
    while (running < AT_ONCE && waiting.length > 0) {
      const file = waiting.shift();
      running += 1;
      send(file).finally(() => {
        running -= 1;
        next();
      });
    }
  };

  const add = (files) => {
    showError("");
    for (const file of files) waiting.push(file);
    next();
  };

  input.addEventListener("change", () => {
    add(Array.from(input.files || []));
    input.value = "";
  });

  // Dropping anywhere on the page sends the files, rather than the browser
  // opening them in place of the page.
  const hasFiles = (event) => Array.from(event.dataTransfer?.types || []).includes("Files");
  document.addEventListener("dragover", (event) => {
    if (!hasFiles(event)) return;
    event.preventDefault();
    drop.classList.add("over");
  });
  document.addEventListener("dragleave", (event) => {
    if (event.relatedTarget === null) drop.classList.remove("over");
  });
  document.addEventListener("drop", (event) => {
    if (!hasFiles(event)) return;
    event.preventDefault();
    drop.classList.remove("over");
    // Folders come with no size and can't be read as files; their own
    // files are sent instead, when the browser lists them.
    const files = [];
    const entries = Array.from(event.dataTransfer.items || [])
      .map((item) => item.webkitGetAsEntry?.())
      .filter(Boolean);
    if (entries.length === 0 || entries.every((entry) => entry.isFile)) {
      add(Array.from(event.dataTransfer.files));
      return;
    }
    const walk = (entry) =>
      new Promise((done) => {
        if (entry.isFile) {
          entry.file(
            (file) => {
              files.push(file);
              done();
            },
            () => done(),
          );
          return;
        }
        const reader = entry.createReader();
        const read = () =>
          reader.readEntries(
            async (children) => {
              if (children.length === 0) {
                done();
                return;
              }
              for (const child of children) await walk(child);
              read();
            },
            () => done(),
          );
        read();
      });
    Promise.all(entries.map(walk)).then(() => add(files));
  });

  list.addEventListener("click", async (event) => {
    const button = event.target.closest("[data-remove]");
    if (!button) return;
    button.disabled = true;
    showError("");
    let response;
    try {
      response = await fetch(`${base}/${button.dataset.remove}`, { method: "DELETE", headers: marked });
    } catch {
      response = null;
    }
    if (response && (response.ok || response.status === 404)) {
      button.closest("li").remove();
      return;
    }
    button.disabled = false;
    showError(response ? await problem(response) : "Couldn't reach the server. Try again.");
  });
})();
