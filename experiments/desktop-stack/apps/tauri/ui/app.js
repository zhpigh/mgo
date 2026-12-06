// Tauri 2 shell UI. Kept in a separate file so the production CSP can remain
// strict (`script-src 'self'`) without allowing inline script execution.
const invoke = (...args) => window.__TAURI__.core.invoke(...args);

function render(snapshot) {
  const devices = document.getElementById("devices");
  devices.replaceChildren();
  for (const device of snapshot.devices) {
    const button = document.createElement("button");
    button.className = "device" + (device.id === snapshot.selected_device_id ? " selected" : "");
    button.type = "button";
    const name = document.createElement("strong");
    name.textContent = device.name;
    const platform = document.createElement("span");
    platform.textContent = device.platform;
    button.append(name, platform);
    button.addEventListener("click", async () => {
      const next = await invoke("select_device", { deviceId: device.id });
      render(next);
    });
    devices.append(button);
  }
  document.getElementById("mirror-status").textContent = snapshot.mirror_status;
  document.getElementById("connection-status").textContent = snapshot.connection_status;
}

async function signalReady() {
  const path = await invoke("get_ready_path");
  if (!path) return;
  // This is an app-declared DOM/IPC readiness marker, not a compositor or
  // GPU-present timestamp. In particular it does not depend on
  // requestAnimationFrame, which can be suspended for an occluded window.
  await invoke("mark_ready", { path });
}

async function start() {
  while (!window.__TAURI__ || !window.__TAURI__.core) {
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
  render(await invoke("get_snapshot"));
  await signalReady();
}

window.addEventListener("DOMContentLoaded", start);
