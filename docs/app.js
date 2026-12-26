(function () {
  "use strict";

  const TOKEN_STORAGE_KEY = "hulk-smash-token-v1";
  const SELECTED_PEER_STORAGE_KEY = "hulk-smash-selected-peer-v1";
  const APP_NAME = "Hulk-Smash";
  const APP_VERSION = "v0.1.0";
  const API_BASE_URL = "https://hulk-smash-production.up.railway.app";
  const POLL_INTERVAL_MS = 2000;
  const SHARED_SYNC_INTERVAL_MS = 1000;
  const MIN_OPACITY = 0.2;
  const MAX_OPACITY = 1.0;

  // Native two-window split: Window A loads ?mode=shell and Window B loads
  // ?mode=chat. A normal browser tab without a mode query keeps the complete
  // single-window page as a fallback.
  const VIEW_MODE = (function () {
    try {
      return new URLSearchParams(window.location.search).get("mode") || "";
    } catch (error) {
      return "";
    }
  })();
  const SHELL_ONLY = VIEW_MODE === "shell";
  const CHAT_ONLY = VIEW_MODE === "chat";
  const SPLIT_MODE = SHELL_ONLY || CHAT_ONLY;
  if (SHELL_ONLY) {
    document.body.classList.add("mode-shell");
  } else if (CHAT_ONLY) {
    document.body.classList.add("mode-chat");
  }

  function normalizeApiBaseUrl(value) {
    const candidate = String(value || "").trim().replace(/\/+$/, "");
    if (!candidate) {
      return "";
    }
    try {
      const parsed = new URL(candidate);
      if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
        return "";
      }
      if (parsed.search || parsed.hash) {
        return "";
      }
      return parsed.toString().replace(/\/+$/, "");
    } catch (error) {
      return "";
    }
  }

  function resolveApiBaseUrl() {
    let configured = "";
    if (typeof API_BASE_URL === "string") {
      configured = API_BASE_URL;
    }

    let queryOverride = "";
    try {
      queryOverride = new URLSearchParams(window.location.search).get("api") || "";
    } catch (error) {
      queryOverride = "";
    }

    return normalizeApiBaseUrl(queryOverride) || normalizeApiBaseUrl(configured);
  }

  const apiBaseUrl = resolveApiBaseUrl();
  const liveMode = Boolean(apiBaseUrl);

  const elements = {
    statusPill: document.getElementById("statusPill"),
    statusText: document.getElementById("statusText"),
    userChip: document.getElementById("userChip"),
    userChipAvatar: document.getElementById("userChipAvatar"),
    userChipName: document.getElementById("userChipName"),
    userChipRole: document.getElementById("userChipRole"),
    logoutButton: document.getElementById("logoutButton"),
    subtitleText: document.getElementById("subtitleText"),

    loginScreen: document.getElementById("loginScreen"),
    loginForm: document.getElementById("loginForm"),
    loginUsername: document.getElementById("loginUsername"),
    loginPassword: document.getElementById("loginPassword"),
    loginButton: document.getElementById("loginButton"),
    loginHint: document.getElementById("loginHint"),
    chatStandby: document.getElementById("chatStandby"),
    chatStandbyNote: document.getElementById("chatStandbyNote"),

    appView: document.getElementById("appView"),
    ownOpacityCard: document.getElementById("ownOpacityCard"),
    ownOpacityTitle: document.getElementById("ownOpacityTitle"),
    ownOpacityNote: document.getElementById("ownOpacityNote"),
    ownLockBadge: document.getElementById("ownLockBadge"),
    ownAppOpacity: document.getElementById("ownAppOpacity"),
    ownAppOpacityValue: document.getElementById("ownAppOpacityValue"),
    ownChatOpacity: document.getElementById("ownChatOpacity"),
    ownChatOpacityValue: document.getElementById("ownChatOpacityValue"),
    ownSyncButton: document.getElementById("ownSyncButton"),
    ownOpacityHint: document.getElementById("ownOpacityHint"),

    userView: document.getElementById("userView"),
    userChatAvatar: document.getElementById("userChatAvatar"),
    userChatHeading: document.getElementById("userChatHeading"),
    userChatMeta: document.getElementById("userChatMeta"),
    userMessageList: document.getElementById("userMessageList"),
    userMessageForm: document.getElementById("userMessageForm"),
    userMessageInput: document.getElementById("userMessageInput"),
    userMessageHint: document.getElementById("userMessageHint"),
    userSendButton: document.getElementById("userSendButton"),

    adminView: document.getElementById("adminView"),
    adminChatAvatar: document.getElementById("adminChatAvatar"),
    adminChatHeading: document.getElementById("adminChatHeading"),
    adminChatMeta: document.getElementById("adminChatMeta"),
    editUserButton: document.getElementById("editUserButton"),
    removeUserButton: document.getElementById("removeUserButton"),
    editUserForm: document.getElementById("editUserForm"),
    editDisplayName: document.getElementById("editDisplayName"),
    editUsername: document.getElementById("editUsername"),
    editPassword: document.getElementById("editPassword"),
    saveEditUserButton: document.getElementById("saveEditUserButton"),
    cancelEditUserButton: document.getElementById("cancelEditUserButton"),
    editUserHint: document.getElementById("editUserHint"),
    adminMessageList: document.getElementById("adminMessageList"),
    adminMessageForm: document.getElementById("adminMessageForm"),
    adminMessageInput: document.getElementById("adminMessageInput"),
    adminMessageHint: document.getElementById("adminMessageHint"),
    adminSendButton: document.getElementById("adminSendButton"),

    remoteOpacityCard: document.getElementById("remoteOpacityCard"),
    remoteOpacityTitle: document.getElementById("remoteOpacityTitle"),
    remoteOpacityNote: document.getElementById("remoteOpacityNote"),
    remoteLockBadge: document.getElementById("remoteLockBadge"),
    remoteAppOpacity: document.getElementById("remoteAppOpacity"),
    remoteAppOpacityValue: document.getElementById("remoteAppOpacityValue"),
    remoteChatOpacity: document.getElementById("remoteChatOpacity"),
    remoteChatOpacityValue: document.getElementById("remoteChatOpacityValue"),
    remoteSyncButton: document.getElementById("remoteSyncButton"),
    remoteLockButton: document.getElementById("remoteLockButton"),
    remoteOpacityHint: document.getElementById("remoteOpacityHint"),

    usersCount: document.getElementById("usersCount"),
    usersAdminActions: document.getElementById("usersAdminActions"),
    adminUserList: document.getElementById("adminUserList"),
    addUserForm: document.getElementById("addUserForm"),
    addDisplayName: document.getElementById("addDisplayName"),
    addUsername: document.getElementById("addUsername"),
    addPassword: document.getElementById("addPassword"),
    addUserButton: document.getElementById("addUserButton"),
    addUserHint: document.getElementById("addUserHint"),
    adminSyncNote: document.getElementById("adminSyncNote"),

    toggleSizeButton: document.getElementById("toggleSizeButton"),
    hideWindowButton: document.getElementById("hideWindowButton"),

    footerNote: document.getElementById("footerNote")
  };

  let token = loadToken();
  let currentUser = null;
  let adminUsers = [];
  let selectedPeerId = null;
  let selectedPeer = null;

  let threadMessages = [];
  let threadLastId = 0;
  let threadRenderedIds = new Set();
  let threadMessagesSignature = "";
  let threadFetchKey = "";

  let pollTimer = null;
  let pollInFlight = false;
  let loginInFlight = false;
  let logoutInFlight = false;
  let sendingMessage = false;
  let editUserSaving = false;
  let removingUser = false;
  let removeConfirmPeerId = null;
  let addUserSaving = false;

  let ownDragging = false;
  let ownSaveInFlight = false;
  let ownSavePending = false;
  let remoteDragging = false;
  let remoteSaveInFlight = false;
  let remoteSavePending = false;

  let adminUsersSignature = "";
  let lastNativeAppOpacity = null;
  let lastNativeChatOpacity = null;
  let restoreInFlight = false;
  let lastRestoreAttemptAt = 0;

  function loadToken() {
    try {
      return window.localStorage.getItem(TOKEN_STORAGE_KEY) || "";
    } catch (error) {
      return "";
    }
  }

  function saveToken(value) {
    try {
      window.localStorage.setItem(TOKEN_STORAGE_KEY, value);
    } catch (error) {
      // Token remains usable in memory when storage is unavailable.
    }
  }

  function clearStoredToken() {
    try {
      window.localStorage.removeItem(TOKEN_STORAGE_KEY);
    } catch (error) {
      // Ignore storage errors.
    }
  }

  function loadSelectedPeerId() {
    try {
      return window.localStorage.getItem(SELECTED_PEER_STORAGE_KEY) || "";
    } catch (error) {
      return "";
    }
  }

  function saveSelectedPeerId(userId) {
    try {
      if (userId) {
        window.localStorage.setItem(SELECTED_PEER_STORAGE_KEY, String(userId));
      } else {
        window.localStorage.removeItem(SELECTED_PEER_STORAGE_KEY);
      }
    } catch (error) {
      // Selection sync is best-effort when storage is unavailable.
    }
  }

  function clearStoredSelectedPeerId() {
    try {
      window.localStorage.removeItem(SELECTED_PEER_STORAGE_KEY);
    } catch (error) {
      // Ignore storage errors.
    }
  }

  function clampOpacity(value, fallback) {
    if (typeof value !== "number" || !Number.isFinite(value)) {
      value = typeof fallback === "number" && Number.isFinite(fallback) ? fallback : 1;
    }
    return Math.min(MAX_OPACITY, Math.max(MIN_OPACITY, value));
  }

  function percentToOpacity(percent, fallback) {
    return clampOpacity(Number(percent) / 100, fallback);
  }

  function opacityToPercent(value, fallback) {
    return Math.round(clampOpacity(value, fallback) * 100);
  }

  function normalizeSessionUser(raw) {
    if (!raw || typeof raw.id !== "string" || !raw.id.trim()) {
      return null;
    }
    if (typeof raw.role !== "string") {
      return null;
    }
    const username = typeof raw.username === "string" ? raw.username.trim() : "";
    if (!username) {
      return null;
    }
    const displayName =
      typeof raw.display_name === "string" && raw.display_name.trim()
        ? raw.display_name.trim()
        : username;
    return {
      id: raw.id.trim(),
      username: username,
      display_name: displayName,
      role: raw.role === "admin" ? "admin" : "user",
      app_opacity: clampOpacity(raw.app_opacity, 1),
      chat_opacity: clampOpacity(raw.chat_opacity, 1),
      sync_opacity: Boolean(raw.sync_opacity),
      opacity_locked: Boolean(raw.opacity_locked)
    };
  }

  function normalizeAdminUser(raw) {
    if (!raw || typeof raw.id !== "string" || !raw.id.trim()) {
      return null;
    }
    const username = typeof raw.username === "string" ? raw.username.trim() : "";
    if (!username) {
      return null;
    }
    const displayName =
      typeof raw.display_name === "string" && raw.display_name.trim()
        ? raw.display_name.trim()
        : username;
    return {
      id: raw.id.trim(),
      username: username,
      display_name: displayName,
      online: Boolean(raw.online),
      last_seen: typeof raw.last_seen === "number" && Number.isFinite(raw.last_seen) ? raw.last_seen : 0,
      app_opacity: clampOpacity(raw.app_opacity, 1),
      chat_opacity: clampOpacity(raw.chat_opacity, 1),
      sync_opacity: Boolean(raw.sync_opacity),
      opacity_locked: Boolean(raw.opacity_locked)
    };
  }

  function normalizeMessage(raw) {
    if (!raw || typeof raw.from_id !== "string" || typeof raw.to_id !== "string") {
      return null;
    }
    if (typeof raw.message !== "string") {
      return null;
    }
    const id = typeof raw.id === "number" ? raw.id : Number(raw.id);
    if (!Number.isFinite(id)) {
      return null;
    }
    return {
      id: id,
      from_id: raw.from_id,
      to_id: raw.to_id,
      message: raw.message,
      timestamp: typeof raw.timestamp === "string" ? raw.timestamp : ""
    };
  }

  function initials(name) {
    const parts = String(name || "")
      .trim()
      .split(/\s+/)
      .filter(Boolean);
    if (parts.length === 0) {
      return "?";
    }
    if (parts.length === 1) {
      return parts[0].slice(0, 2).toUpperCase();
    }
    return (parts[0][0] + parts[parts.length - 1][0]).toUpperCase();
  }

  function formatUsername(username) {
    const value = String(username || "").trim();
    if (!value) {
      return "";
    }
    return value.charAt(0) === "@" ? value : "@" + value;
  }

  function pad(value) {
    return String(value).padStart(2, "0");
  }

  function formatClockTime(date) {
    return pad(date.getHours()) + ":" + pad(date.getMinutes()) + ":" + pad(date.getSeconds());
  }

  function formatMessageTime(timestamp) {
    const date = new Date(timestamp);
    if (Number.isNaN(date.getTime())) {
      return "";
    }
    return date.toLocaleTimeString([], {
      hour: "2-digit",
      minute: "2-digit"
    });
  }

  function setStatus(label, checking) {
    elements.statusText.textContent = label;
    elements.statusPill.classList.toggle("is-checking", Boolean(checking));
    elements.statusPill.classList.toggle("is-offline", !checking && label !== "Online");
  }

  function setHint(element, message, tone) {
    element.textContent = message;
    element.classList.toggle("is-error", tone === "error");
    element.classList.toggle("is-success", tone === "success");
  }

  function parseErrorMessage(payload, fallback) {
    if (payload && typeof payload.error === "string" && payload.error.trim()) {
      return payload.error.trim();
    }
    return fallback;
  }

  function errorMessage(error, fallback) {
    if (error && typeof error.message === "string" && error.message.trim()) {
      return error.message.trim();
    }
    return fallback;
  }

  async function fetchJson(url, options, timeoutMs) {
    const controller = typeof AbortController === "function" ? new AbortController() : null;
    const timeoutId = controller
      ? window.setTimeout(function () {
          controller.abort();
        }, timeoutMs)
      : null;
    const requestOptions = Object.assign({}, options || {});
    if (controller) {
      requestOptions.signal = controller.signal;
    }

    try {
      const response = await fetch(url, requestOptions);
      const text = await response.text();
      let payload = null;
      if (text) {
        try {
          payload = JSON.parse(text);
        } catch (error) {
          payload = { raw: text };
        }
      }
      return { response: response, payload: payload };
    } catch (error) {
      if (error && error.name === "AbortError") {
        throw new Error("Request timed out.");
      }
      throw error;
    } finally {
      if (timeoutId !== null) {
        window.clearTimeout(timeoutId);
      }
    }
  }

  async function apiRequest(path, options) {
    if (!liveMode) {
      throw new Error("Backend URL is not configured.");
    }
    const settings = options || {};
    const method = settings.method || "GET";
    const headers = Object.assign(
      { Accept: "application/json" },
      settings.headers || {}
    );
    if (token) {
      headers.Authorization = "Bearer " + token;
    }
    let body;
    if (settings.body !== undefined) {
      headers["Content-Type"] = "application/json";
      body = JSON.stringify(settings.body);
    }
    const result = await fetchJson(
      apiBaseUrl + path,
      { method: method, headers: headers, body: body },
      settings.timeoutMs || 12000
    );
    if (!result.response.ok) {
      const error = new Error(
        parseErrorMessage(result.payload, "Server returned HTTP " + result.response.status + ".")
      );
      error.status = result.response.status;
      throw error;
    }
    return result.payload;
  }

  function sendNativeMessage(message) {
    try {
      window.chrome?.webview?.postMessage?.(message);
    } catch (error) {
      // Running in a regular browser tab without the native bridge.
    }
  }

  function isNativeHost() {
    return Boolean(
      window.chrome &&
        window.chrome.webview &&
        typeof window.chrome.webview.postMessage === "function"
    );
  }

  function setOpacityVars(appValue, chatValue) {
    const appOpacity = clampOpacity(appValue, 1);
    const chatOpacity = clampOpacity(chatValue, 1);
    const nativeHost = isNativeHost();
    // Both native windows use whole-window SetLayeredWindowAttributes LWA_ALPHA
    // via set_app_opacity / set_chat_opacity. Keep CSS chat transparency only
    // for the normal browser fallback where no native layered window exists.
    document.documentElement.style.setProperty(
      "--chat-opacity",
      nativeHost ? "1" : String(chatOpacity)
    );
    if (CHAT_ONLY) {
      // The companion window owns only the chat window alpha.
      if (chatOpacity !== lastNativeChatOpacity) {
        lastNativeChatOpacity = chatOpacity;
        sendNativeMessage({ type: "set_chat_opacity", value: chatOpacity });
      }
      return;
    }
    if (appOpacity !== lastNativeAppOpacity) {
      lastNativeAppOpacity = appOpacity;
      sendNativeMessage({ type: "set_app_opacity", value: appOpacity });
    }
    if (chatOpacity !== lastNativeChatOpacity) {
      lastNativeChatOpacity = chatOpacity;
      sendNativeMessage({ type: "set_chat_opacity", value: chatOpacity });
    }
  }

  function updateTopbarUser() {
    if (!currentUser) {
      return;
    }
    elements.userChipAvatar.textContent = initials(currentUser.display_name);
    elements.userChipName.textContent = currentUser.display_name;
    elements.userChipRole.textContent =
      currentUser.role === "admin" ? "Admin" : formatUsername(currentUser.username);
    elements.subtitleText.textContent =
      currentUser.role === "admin" ? "Admin console" : "Direct messages";
  }

  function renderOwnControls() {
    if (!currentUser) {
      return;
    }
    const user = currentUser;
    const locked = user.role === "user" && Boolean(user.opacity_locked);
    const appOpacity = clampOpacity(user.app_opacity, 1);
    const chatOpacity = clampOpacity(user.chat_opacity, 1);
    const appPercent = opacityToPercent(appOpacity, 1);
    const chatPercent = opacityToPercent(chatOpacity, 1);

    if (!ownDragging && !ownSaveInFlight) {
      elements.ownAppOpacity.value = String(appPercent);
      elements.ownChatOpacity.value = String(chatPercent);
    }
    elements.ownAppOpacityValue.textContent = appPercent + "%";
    elements.ownChatOpacityValue.textContent = chatPercent + "%";
    elements.ownAppOpacity.disabled = locked;
    elements.ownChatOpacity.disabled = locked;
    elements.ownSyncButton.disabled = locked;
    elements.ownLockBadge.hidden = !locked;
    elements.ownSyncButton.textContent =
      "Sync: " + (user.sync_opacity ? "On" : "Off");
    elements.ownSyncButton.setAttribute("aria-pressed", String(Boolean(user.sync_opacity)));
    elements.ownOpacityTitle.textContent =
      user.role === "admin" ? "My Opacity Controls" : "Opacity Controls";
    elements.ownOpacityNote.textContent = locked
      ? "Locked by admin. Live admin values are still applied."
      : "Adjust how the app and chat appear on this device.";
    setOpacityVars(appOpacity, chatOpacity);
  }

  function applyServerOwnUser(user) {
    if (!currentUser) {
      return;
    }
    const preserveLocal =
      (ownDragging || ownSaveInFlight) &&
      !(user.role === "user" && user.opacity_locked);
    if (preserveLocal) {
      user.app_opacity = currentUser.app_opacity;
      user.chat_opacity = currentUser.chat_opacity;
      user.sync_opacity = currentUser.sync_opacity;
    }
    currentUser = user;
    updateTopbarUser();
    renderOwnControls();
  }

  async function fetchMe() {
    const user = normalizeSessionUser(await apiRequest("/api/me"));
    if (!user) {
      throw new Error("Server returned an unexpected profile.");
    }
    return user;
  }

  function resetThread() {
    threadMessages = [];
    threadLastId = 0;
    threadRenderedIds = new Set();
    threadMessagesSignature = "";
  }

  function mergeThreadMessages(incoming) {
    let changed = false;
    for (const raw of incoming || []) {
      const message = normalizeMessage(raw);
      if (!message || threadRenderedIds.has(message.id)) {
        continue;
      }
      threadRenderedIds.add(message.id);
      threadMessages.push(message);
      if (message.id > threadLastId) {
        threadLastId = message.id;
      }
      changed = true;
    }
    if (changed) {
      threadMessages.sort(function (left, right) {
        return left.id - right.id;
      });
    }
    return changed;
  }

  function updateUserComposer() {
    const unavailable = !liveMode || !currentUser || currentUser.role !== "user";
    elements.userMessageInput.disabled = unavailable;
    elements.userSendButton.disabled = unavailable || sendingMessage;
    elements.userSendButton.textContent = sendingMessage ? "Sending..." : "Send";
  }

  function updateAdminComposer() {
    const hasPeer = Boolean(selectedPeer);
    const unavailable = !liveMode || !currentUser || currentUser.role !== "admin" || !hasPeer;
    elements.adminMessageInput.disabled = unavailable;
    elements.adminSendButton.disabled = unavailable || sendingMessage;
    elements.adminSendButton.textContent = sendingMessage ? "Sending..." : "Send";
    elements.adminMessageInput.placeholder = hasPeer
      ? "Write a message to " + selectedPeer.display_name + "..."
      : "Select a user to start chatting...";
  }

  function appendEmptyState(container, text) {
    const empty = document.createElement("p");
    empty.className = "empty-state";
    empty.textContent = text;
    container.appendChild(empty);
  }

  function renderThread(scrollToBottom) {
    if (!currentUser) {
      return;
    }
    const isAdmin = currentUser.role === "admin";
    const container = isAdmin ? elements.adminMessageList : elements.userMessageList;
    const peerLabel = isAdmin
      ? selectedPeer
        ? selectedPeer.display_name
        : ""
      : "Admin";
    const signature = JSON.stringify({
      self: currentUser.id,
      role: currentUser.role,
      peer: isAdmin && selectedPeer ? selectedPeer.id : "",
      peerLabel: peerLabel,
      messages: threadMessages.map(function (message) {
        return [message.id, message.from_id];
      })
    });
    if (signature === threadMessagesSignature) {
      return;
    }
    threadMessagesSignature = signature;
    container.replaceChildren();

    if (!liveMode) {
      appendEmptyState(container, "Backend URL is not configured.");
      return;
    }
    if (isAdmin && !selectedPeer) {
      appendEmptyState(
        container,
        "Select a user from the sidebar to open a direct 1-on-1 chat."
      );
      return;
    }
    if (threadMessages.length === 0) {
      appendEmptyState(
        container,
        isAdmin
          ? "No messages yet. Say hello to " + selectedPeer.display_name + "."
          : "No messages yet. Send a message to the admin."
      );
      return;
    }

    for (const message of threadMessages) {
      const own = message.from_id === currentUser.id;
      const wrapper = document.createElement("article");
      wrapper.className = "message " + (own ? "user" : "peer");

      const meta = document.createElement("div");
      meta.className = "message-meta";
      const senderName = own ? "You" : peerLabel || "Admin";
      const time = formatMessageTime(message.timestamp);
      meta.textContent = time ? senderName + " · " + time : senderName;

      const text = document.createElement("p");
      text.textContent = message.message;

      wrapper.appendChild(meta);
      wrapper.appendChild(text);
      container.appendChild(wrapper);
    }
    if (scrollToBottom) {
      container.scrollTop = container.scrollHeight;
    }
  }

  function renderAdminUsers() {
    const count = adminUsers.length;
    elements.usersCount.textContent = count + (count === 1 ? " user" : " users");

    const signature = JSON.stringify({
      selected: selectedPeerId,
      users: adminUsers.map(function (user) {
        return [
          user.id,
          user.display_name,
          user.username,
          user.online,
          user.opacity_locked
        ];
      })
    });
    if (signature === adminUsersSignature) {
      return;
    }
    adminUsersSignature = signature;
    elements.adminUserList.replaceChildren();

    if (count === 0) {
      const empty = document.createElement("p");
      empty.className = "people-empty";
      empty.textContent = "No users yet. Add a user below.";
      elements.adminUserList.appendChild(empty);
      return;
    }

    for (const user of adminUsers) {
      const button = document.createElement("button");
      button.type = "button";
      button.className =
        "person-item" + (selectedPeerId === user.id ? " is-active" : "");
      if (selectedPeerId === user.id) {
        button.setAttribute("aria-current", "true");
      }

      const avatar = document.createElement("span");
      avatar.className = "avatar";
      avatar.setAttribute("aria-hidden", "true");
      avatar.textContent = initials(user.display_name);

      const main = document.createElement("span");
      main.className = "person-main";

      const top = document.createElement("span");
      top.className = "person-top";

      const name = document.createElement("span");
      name.className = "person-name";
      name.textContent = user.display_name;

      const username = document.createElement("span");
      username.className = "person-handle";
      username.textContent = formatUsername(user.username);

      top.appendChild(name);
      top.appendChild(username);

      const presence = document.createElement("span");
      presence.className = "presence";

      const dot = document.createElement("span");
      dot.className = "presence-dot" + (user.online ? " online" : "");
      dot.setAttribute("aria-hidden", "true");

      const presenceLabel = document.createElement("span");
      presenceLabel.textContent = user.online ? "Online" : "Offline";

      presence.appendChild(dot);
      presence.appendChild(presenceLabel);
      if (user.opacity_locked) {
        const lockTag = document.createElement("span");
        lockTag.className = "presence-tag";
        lockTag.textContent = "Locked";
        presence.appendChild(lockTag);
      }

      main.appendChild(top);
      main.appendChild(presence);
      button.appendChild(avatar);
      button.appendChild(main);
      button.addEventListener("click", function () {
        selectAdminPeer(user.id);
      });
      elements.adminUserList.appendChild(button);
    }
  }

  function renderRemoteOpacity() {
    const peer = selectedPeer;
    elements.remoteOpacityCard.hidden = !peer;
    if (!peer) {
      return;
    }
    const appPercent = opacityToPercent(peer.app_opacity, 1);
    const chatPercent = opacityToPercent(peer.chat_opacity, 1);
    if (!remoteDragging && !remoteSaveInFlight) {
      elements.remoteAppOpacity.value = String(appPercent);
      elements.remoteChatOpacity.value = String(chatPercent);
    }
    elements.remoteAppOpacityValue.textContent = appPercent + "%";
    elements.remoteChatOpacityValue.textContent = chatPercent + "%";
    elements.remoteSyncButton.textContent =
      "Sync: " + (peer.sync_opacity ? "On" : "Off");
    elements.remoteSyncButton.setAttribute(
      "aria-pressed",
      String(Boolean(peer.sync_opacity))
    );
    elements.remoteLockButton.textContent =
      "Lock user controls: " + (peer.opacity_locked ? "On" : "Off");
    elements.remoteLockButton.setAttribute(
      "aria-pressed",
      String(Boolean(peer.opacity_locked))
    );
    elements.remoteLockBadge.hidden = !peer.opacity_locked;
    elements.remoteOpacityTitle.textContent = "User Opacity";
    elements.remoteOpacityNote.textContent =
      "Controls apply live to " + peer.display_name + ".";
  }

  function renderAdminChatHeader() {
    const peer = selectedPeer;
    const hasPeer = Boolean(peer);
    elements.usersAdminActions.hidden = !hasPeer;
    elements.editUserButton.hidden = !hasPeer;
    elements.removeUserButton.hidden = !hasPeer;
    elements.editUserButton.disabled = removingUser;
    elements.removeUserButton.disabled = removingUser;
    elements.removeUserButton.textContent =
      hasPeer && removeConfirmPeerId === peer.id ? "Confirm remove" : "Remove";
    elements.adminChatAvatar.hidden = !hasPeer;

    if (!hasPeer) {
      elements.adminChatHeading.textContent = "Direct messages";
      elements.adminChatMeta.textContent = selectedPeerId
        ? "Opening selected chat..."
        : "Select a user to open their direct chat.";
      elements.editUserForm.hidden = true;
      return;
    }
    elements.adminChatAvatar.textContent = initials(peer.display_name);
    elements.adminChatHeading.textContent = peer.display_name;
    elements.adminChatMeta.textContent =
      formatUsername(peer.username) + " · " + (peer.online ? "Online" : "Offline");
  }

  function updateAdminUserInCache(updated) {
    const index = adminUsers.findIndex(function (user) {
      return user.id === updated.id;
    });
    if (index === -1) {
      adminUsers.push(updated);
    } else {
      adminUsers[index] = updated;
    }
    if (selectedPeerId === updated.id) {
      selectedPeer = updated;
    }
    adminUsersSignature = "";
  }

  async function refreshAdminUsers() {
    const raw = await apiRequest("/api/admin/users");
    const list = raw && Array.isArray(raw.users) ? raw.users : null;
    if (!list) {
      throw new Error("Server returned an unexpected user list.");
    }
    const nextUsers = list.map(normalizeAdminUser).filter(Boolean);
    const previousPeer = selectedPeer;
    const hadSelection = Boolean(selectedPeerId);
    if (selectedPeerId) {
      const found = nextUsers.find(function (user) {
        return user.id === selectedPeerId;
      });
      if (!found) {
        selectedPeerId = null;
        selectedPeer = null;
        if (SPLIT_MODE) {
          clearStoredSelectedPeerId();
        }
        resetThread();
        threadFetchKey = "";
        elements.editUserForm.hidden = true;
        elements.adminMessageInput.value = "";
        setHint(elements.adminMessageHint, "Select a user to start chatting.", "");
        renderThread();
        updateAdminComposer();
      } else if (previousPeer && (remoteDragging || remoteSaveInFlight)) {
        found.app_opacity = previousPeer.app_opacity;
        found.chat_opacity = previousPeer.chat_opacity;
        found.sync_opacity = previousPeer.sync_opacity;
        found.opacity_locked = previousPeer.opacity_locked;
        selectedPeer = found;
      } else {
        selectedPeer = found;
      }
    }
    adminUsers = nextUsers;
    renderAdminUsers();
    renderAdminChatHeader();
    renderRemoteOpacity();
    updateAdminComposer();
    if (hadSelection && selectedPeerId && selectedPeer && !previousPeer) {
      // Selection was restored from shared storage before the user list
      // arrived (for example, Window B opening with an admin-selected peer).
      setHint(
        elements.adminMessageHint,
        "Private chat with " + selectedPeer.display_name + ".",
        ""
      );
      renderThread();
      fetchThreadMessages();
    }
    elements.adminSyncNote.textContent = "Updated " + formatClockTime(new Date());
  }

  function selectAdminPeer(userId, options) {
    const found = adminUsers.find(function (user) {
      return user.id === userId;
    });
    if (!found) {
      return;
    }
    const persist = !options || options.persist !== false;
    if (selectedPeerId !== userId) {
      selectedPeerId = userId;
      removeConfirmPeerId = null;
      resetThread();
      threadFetchKey = "";
      elements.editUserForm.hidden = true;
      elements.editPassword.value = "";
      setHint(elements.editUserHint, "", "");
      elements.adminMessageInput.value = "";
    }
    if (SPLIT_MODE && persist) {
      saveSelectedPeerId(userId);
    }
    selectedPeer = found;
    setHint(elements.adminMessageHint, "Private chat with " + found.display_name + ".", "");
    renderAdminUsers();
    renderAdminChatHeader();
    renderRemoteOpacity();
    updateAdminComposer();
    renderThread(true);
    fetchThreadMessages();
  }

  function clearAdminSelection(options) {
    const persist = !options || options.persist !== false;
    selectedPeerId = null;
    selectedPeer = null;
    if (SPLIT_MODE && persist) {
      clearStoredSelectedPeerId();
    }
    removeConfirmPeerId = null;
    resetThread();
    threadFetchKey = "";
    elements.editUserForm.hidden = true;
    elements.editPassword.value = "";
    elements.adminMessageInput.value = "";
    setHint(elements.editUserHint, "", "");
    setHint(elements.remoteOpacityHint, "", "");
    setHint(elements.adminMessageHint, "Select a user to start chatting.", "");
    renderAdminUsers();
    renderAdminChatHeader();
    renderRemoteOpacity();
    updateAdminComposer();
    renderThread();
  }

  function syncAdminSelectionFromStorage() {
    if (!SPLIT_MODE || !currentUser || currentUser.role !== "admin") {
      return;
    }
    const stored = loadSelectedPeerId();
    if ((stored || null) === selectedPeerId) {
      return;
    }
    if (!stored) {
      clearAdminSelection({ persist: false });
      return;
    }
    selectedPeerId = stored;
    selectedPeer = null;
    removeConfirmPeerId = null;
    resetThread();
    threadFetchKey = "";
    elements.editUserForm.hidden = true;
    elements.editPassword.value = "";
    setHint(elements.editUserHint, "", "");
    elements.adminMessageInput.value = "";
    const found = adminUsers.find(function (user) {
      return user.id === stored;
    });
    if (found) {
      selectAdminPeer(stored, { persist: false });
      return;
    }
    renderAdminUsers();
    renderAdminChatHeader();
    renderRemoteOpacity();
    updateAdminComposer();
    renderThread();
    if (liveMode && token) {
      refreshAdminUsers().catch(function () {
        // The next poll refreshes the user list.
      });
    }
  }

  async function fetchThreadMessages() {
    if (!currentUser || !liveMode || !token) {
      return false;
    }
    const isAdmin = currentUser.role === "admin";
    if (isAdmin && !selectedPeerId) {
      return false;
    }
    const userId = currentUser.id;
    const peerId = isAdmin ? selectedPeerId : null;
    const key = isAdmin ? "admin:" + peerId : "user:" + userId;
    if (threadFetchKey === key) {
      return false;
    }
    threadFetchKey = key;
    const afterId = threadLastId;
    try {
      const query = isAdmin
        ? "?peer_id=" +
          encodeURIComponent(peerId) +
          "&after_id=" +
          encodeURIComponent(String(afterId))
        : "?after_id=" + encodeURIComponent(String(afterId));
      const payload = await apiRequest("/api/messages" + query);
      if (!currentUser || currentUser.id !== userId) {
        return false;
      }
      if (isAdmin && selectedPeerId !== peerId) {
        return false;
      }
      if ((isAdmin ? "admin:" + selectedPeerId : "user:" + currentUser.id) !== key) {
        return false;
      }
      const list = payload && Array.isArray(payload.messages) ? payload.messages : null;
      if (!list) {
        throw new Error("Server returned an unexpected message list.");
      }
      let maxId = afterId;
      for (const item of list) {
        if (item && typeof item.id === "number" && item.id > maxId) {
          maxId = item.id;
        }
      }
      threadLastId = maxId;
      if (mergeThreadMessages(list)) {
        renderThread(true);
      }
      return true;
    } catch (error) {
      if (error.status === 401) {
        expireSession("Session expired. Please sign in again.");
        return false;
      }
      setStatus("Offline", false);
      return false;
    } finally {
      if (threadFetchKey === key) {
        threadFetchKey = "";
      }
    }
  }

  async function pollTick() {
    if (!liveMode || !token || !currentUser || pollInFlight) {
      return;
    }
    pollInFlight = true;
    const activeToken = token;
    try {
      const me = await fetchMe();
      if (token !== activeToken) {
        return;
      }
      applyServerOwnUser(me);
      setStatus("Online", false);
      if (me.role === "admin") {
        await refreshAdminUsers();
        if (token !== activeToken) {
          return;
        }
        if (selectedPeerId) {
          await fetchThreadMessages();
        }
      } else {
        await fetchThreadMessages();
      }
    } catch (error) {
      if (token !== activeToken) {
        return;
      }
      if (error.status === 401) {
        expireSession("Session expired. Please sign in again.");
        return;
      }
      setStatus("Offline", false);
      if (currentUser && currentUser.role === "admin") {
        elements.adminSyncNote.textContent =
          "Sync failed: " + errorMessage(error, "network error");
      }
    } finally {
      pollInFlight = false;
    }
  }

  function startPolling() {
    if (pollTimer !== null) {
      window.clearInterval(pollTimer);
    }
    pollTimer = window.setInterval(pollTick, POLL_INTERVAL_MS);
    pollTick();
  }

  function clearSessionState() {
    if (pollTimer !== null) {
      window.clearInterval(pollTimer);
      pollTimer = null;
    }
    token = "";
    clearStoredToken();
    if (SPLIT_MODE) {
      clearStoredSelectedPeerId();
    }
    currentUser = null;
    adminUsers = [];
    selectedPeerId = null;
    selectedPeer = null;
    adminUsersSignature = "";
    resetThread();
    threadFetchKey = "";
    ownDragging = false;
    ownSaveInFlight = false;
    ownSavePending = false;
    remoteDragging = false;
    remoteSaveInFlight = false;
    remoteSavePending = false;
    sendingMessage = false;
    editUserSaving = false;
    removingUser = false;
    removeConfirmPeerId = null;
    addUserSaving = false;
    pollInFlight = false;

    elements.editUserForm.hidden = true;
    elements.userMessageInput.value = "";
    elements.adminMessageInput.value = "";
    elements.addDisplayName.value = "";
    elements.addUsername.value = "";
    elements.addPassword.value = "";
    elements.editPassword.value = "";
    elements.loginPassword.value = "";
    elements.remoteOpacityCard.hidden = true;
    elements.toggleSizeButton.hidden = true;
    setHint(elements.ownOpacityHint, "", "");
    setHint(elements.remoteOpacityHint, "", "");
    setHint(elements.userMessageHint, "", "");
    setHint(elements.adminMessageHint, "", "");
    setHint(elements.editUserHint, "", "");
    setHint(elements.addUserHint, "", "");
    setOpacityVars(1, 1);
  }

  function showLoginScreen(message, tone) {
    elements.appView.hidden = true;
    elements.logoutButton.hidden = true;
    elements.userChip.hidden = true;
    elements.toggleSizeButton.hidden = true;
    if (CHAT_ONLY) {
      // Window B is the frameless chat companion; sign-in happens in
      // Window A (?mode=shell), so show a standby notice instead of a form.
      elements.loginScreen.hidden = true;
      elements.chatStandby.hidden = false;
      const note =
        message || "Sign in from the Hulk-Smash window to start chatting.";
      elements.chatStandbyNote.textContent = note;
      setHint(elements.loginHint, "", "");
      return;
    }
    elements.chatStandby.hidden = true;
    elements.loginScreen.hidden = false;
    setHint(elements.loginHint, message || "", tone || "");
  }

  function expireSession(message) {
    if (!currentUser && !token) {
      return;
    }
    clearSessionState();
    showLoginScreen(message || "Session expired. Please sign in again.", "error");
    setStatus("Signed out", false);
  }

  function enterApp(user) {
    currentUser = user;
    elements.loginScreen.hidden = true;
    elements.chatStandby.hidden = true;
    elements.appView.hidden = false;
    elements.logoutButton.hidden = false;
    elements.logoutButton.disabled = false;
    elements.userChip.hidden = false;
    updateTopbarUser();

    const isAdmin = user.role === "admin";
    elements.adminView.hidden = !isAdmin;
    elements.userView.hidden = isAdmin;
    elements.toggleSizeButton.hidden = !isAdmin;
    resetThread();
    threadFetchKey = "";

    if (isAdmin) {
      adminUsers = [];
      adminUsersSignature = "";
      selectedPeerId = (SPLIT_MODE ? loadSelectedPeerId() : "") || null;
      selectedPeer = null;
      elements.editUserForm.hidden = true;
      renderAdminUsers();
      renderAdminChatHeader();
      renderRemoteOpacity();
      updateAdminComposer();
      renderThread();
    } else {
      setHint(elements.userMessageHint, "Send a direct message to the admin.", "");
      updateUserComposer();
      renderThread();
    }
    renderOwnControls();
    setStatus("Online", false);
    startPolling();
  }

  function handleStorageEvent(event) {
    if (!SPLIT_MODE || !event) {
      return;
    }
    if (event.key === null || event.key === TOKEN_STORAGE_KEY) {
      const storedToken = loadToken();
      if (storedToken !== token) {
        if (!storedToken) {
          clearSessionState();
          showLoginScreen("Signed out.", "");
          setStatus("Signed out", false);
        } else {
          token = storedToken;
          restoreSession();
        }
      }
    }
    if (event.key === null || event.key === SELECTED_PEER_STORAGE_KEY) {
      syncAdminSelectionFromStorage();
    }
  }

  async function restoreSession() {
    if (!liveMode || !token || restoreInFlight) {
      return;
    }
    const activeToken = token;
    restoreInFlight = true;
    setStatus("Checking", true);
    try {
      const me = await fetchMe();
      if (token !== activeToken) {
        return;
      }
      enterApp(me);
    } catch (error) {
      if (token !== activeToken) {
        return;
      }
      if (error.status === 401) {
        clearSessionState();
        showLoginScreen("Session expired. Please sign in again.", "error");
        setStatus("Signed out", false);
      } else if (CHAT_ONLY) {
        // Keep the shared login token intact; Window A owns sign-in and the
        // chat companion retries once the network is reachable again.
        showLoginScreen(
          "Could not restore session: " + errorMessage(error, "network error"),
          "error"
        );
        setStatus("Offline", false);
        window.setTimeout(function () {
          if (!currentUser && token && loadToken() === token) {
            restoreSession();
          }
        }, 3000);
      } else {
        clearSessionState();
        showLoginScreen(
          "Could not restore session: " + errorMessage(error, "network error"),
          "error"
        );
        setStatus("Offline", false);
      }
    } finally {
      restoreInFlight = false;
    }
  }

  async function handleLoginSubmit(event) {
    event.preventDefault();
    if (loginInFlight) {
      return;
    }
    const username = elements.loginUsername.value.trim();
    const password = elements.loginPassword.value;
    if (!username || !password) {
      setHint(elements.loginHint, "Enter your username and password.", "error");
      if (!username) {
        elements.loginUsername.focus();
      } else {
        elements.loginPassword.focus();
      }
      return;
    }
    if (!liveMode) {
      setHint(elements.loginHint, "Backend URL is not configured.", "error");
      return;
    }

    loginInFlight = true;
    elements.loginButton.disabled = true;
    elements.loginButton.textContent = "Signing in...";
    setHint(elements.loginHint, "Signing in...", "");
    setStatus("Checking", true);
    try {
      const payload = await apiRequest("/api/auth/login", {
        method: "POST",
        body: { username: username, password: password }
      });
      const user = payload ? normalizeSessionUser(payload.user) : null;
      if (!payload || typeof payload.token !== "string" || !payload.token || !user) {
        throw new Error("Server returned an unexpected login response.");
      }
      token = payload.token;
      saveToken(token);
      elements.loginPassword.value = "";
      setHint(elements.loginHint, "", "");
      enterApp(user);
    } catch (error) {
      if (error.status === 401) {
        setHint(elements.loginHint, "Invalid username or password.", "error");
      } else {
        setHint(
          elements.loginHint,
          "Sign in failed: " + errorMessage(error, "network error"),
          "error"
        );
      }
      setStatus("Offline", false);
    } finally {
      loginInFlight = false;
      elements.loginButton.disabled = false;
      elements.loginButton.textContent = "Sign in";
    }
  }

  async function handleLogout() {
    if (logoutInFlight) {
      return;
    }
    logoutInFlight = true;
    elements.logoutButton.disabled = true;
    const activeToken = token;
    try {
      if (activeToken && liveMode) {
        await fetchJson(
          apiBaseUrl + "/api/auth/logout",
          {
            method: "POST",
            headers: {
              Accept: "application/json",
              Authorization: "Bearer " + activeToken
            }
          },
          8000
        );
      }
    } catch (error) {
      // Local session is cleared even if the network logout fails.
    } finally {
      logoutInFlight = false;
      clearSessionState();
      showLoginScreen("Signed out.", "");
      setStatus("Signed out", false);
      elements.loginUsername.focus();
    }
  }

  function handleOwnSliderInput(changed) {
    if (!currentUser) {
      return;
    }
    if (currentUser.role === "user" && currentUser.opacity_locked) {
      return;
    }
    let app = percentToOpacity(elements.ownAppOpacity.value, currentUser.app_opacity);
    let chat = percentToOpacity(elements.ownChatOpacity.value, currentUser.chat_opacity);
    if (currentUser.sync_opacity) {
      if (changed === "app") {
        chat = app;
      } else {
        app = chat;
      }
      elements.ownAppOpacity.value = String(Math.round(app * 100));
      elements.ownChatOpacity.value = String(Math.round(chat * 100));
    }
    currentUser.app_opacity = app;
    currentUser.chat_opacity = chat;
    elements.ownAppOpacityValue.textContent = Math.round(app * 100) + "%";
    elements.ownChatOpacityValue.textContent = Math.round(chat * 100) + "%";
    setOpacityVars(app, chat);
    setHint(elements.ownOpacityHint, "", "");
  }

  async function saveOwnOpacity() {
    if (!currentUser || !liveMode || !token) {
      return;
    }
    if (ownSaveInFlight) {
      ownSavePending = true;
      return;
    }
    if (currentUser.role === "user" && currentUser.opacity_locked) {
      return;
    }
    const appOpacity = percentToOpacity(
      elements.ownAppOpacity.value,
      currentUser.app_opacity
    );
    let chatOpacity = percentToOpacity(
      elements.ownChatOpacity.value,
      currentUser.chat_opacity
    );
    const syncOpacity = Boolean(currentUser.sync_opacity);
    if (syncOpacity) {
      chatOpacity = appOpacity;
    }

    ownSaveInFlight = true;
    try {
      const updated = normalizeSessionUser(
        await apiRequest("/api/me/opacity", {
          method: "PATCH",
          body: {
            app_opacity: appOpacity,
            chat_opacity: chatOpacity,
            sync_opacity: syncOpacity
          }
        })
      );
      if (!updated) {
        throw new Error("Server returned an unexpected profile.");
      }
      if (!currentUser || currentUser.id !== updated.id) {
        return;
      }
      if (!ownSavePending && !ownDragging) {
        currentUser = Object.assign({}, currentUser, updated);
        setHint(elements.ownOpacityHint, "", "");
      }
    } catch (error) {
      if (error.status === 401) {
        expireSession("Session expired. Please sign in again.");
        return;
      }
      if (error.status === 403) {
        setHint(elements.ownOpacityHint, "Controls are locked by admin.", "error");
      } else {
        setHint(
          elements.ownOpacityHint,
          "Could not save opacity: " + errorMessage(error, "network error"),
          "error"
        );
      }
      try {
        const me = await fetchMe();
        if (currentUser) {
          currentUser = me;
          updateTopbarUser();
        }
      } catch (ignore) {
        // Keep the last known state when the server is unreachable.
      }
    } finally {
      ownSaveInFlight = false;
      if (currentUser) {
        renderOwnControls();
      }
      if (ownSavePending) {
        ownSavePending = false;
        saveOwnOpacity();
      }
    }
  }

  function toggleOwnSync() {
    if (!currentUser) {
      return;
    }
    if (currentUser.role === "user" && currentUser.opacity_locked) {
      return;
    }
    currentUser.sync_opacity = !currentUser.sync_opacity;
    if (currentUser.sync_opacity) {
      const app = clampOpacity(currentUser.app_opacity, 1);
      currentUser.chat_opacity = app;
    }
    elements.ownAppOpacity.value = String(opacityToPercent(currentUser.app_opacity, 1));
    elements.ownChatOpacity.value = String(opacityToPercent(currentUser.chat_opacity, 1));
    setHint(elements.ownOpacityHint, "", "");
    renderOwnControls();
    saveOwnOpacity();
  }

  function handleRemoteSliderInput(changed) {
    if (!selectedPeer) {
      return;
    }
    let app = percentToOpacity(elements.remoteAppOpacity.value, selectedPeer.app_opacity);
    let chat = percentToOpacity(elements.remoteChatOpacity.value, selectedPeer.chat_opacity);
    if (selectedPeer.sync_opacity) {
      if (changed === "app") {
        chat = app;
      } else {
        app = chat;
      }
      elements.remoteAppOpacity.value = String(Math.round(app * 100));
      elements.remoteChatOpacity.value = String(Math.round(chat * 100));
    }
    selectedPeer.app_opacity = app;
    selectedPeer.chat_opacity = chat;
    const cached = adminUsers.find(function (user) {
      return user.id === selectedPeer.id;
    });
    if (cached) {
      cached.app_opacity = app;
      cached.chat_opacity = chat;
    }
    elements.remoteAppOpacityValue.textContent = Math.round(app * 100) + "%";
    elements.remoteChatOpacityValue.textContent = Math.round(chat * 100) + "%";
    setHint(elements.remoteOpacityHint, "", "");
  }

  async function saveRemoteOpacity() {
    if (!selectedPeer || !liveMode || !token) {
      return;
    }
    if (remoteSaveInFlight) {
      remoteSavePending = true;
      return;
    }
    const peer = selectedPeer;
    const targetId = peer.id;
    const payload = {
      app_opacity: clampOpacity(peer.app_opacity, 1),
      chat_opacity: clampOpacity(peer.chat_opacity, 1),
      sync_opacity: Boolean(peer.sync_opacity),
      opacity_locked: Boolean(peer.opacity_locked)
    };
    remoteSaveInFlight = true;
    try {
      const raw = await apiRequest(
        "/api/admin/users/" + encodeURIComponent(targetId) + "/opacity",
        { method: "PATCH", body: payload }
      );
      const updated = normalizeAdminUser(raw);
      if (!updated) {
        throw new Error("Server returned an unexpected user.");
      }
      if (!remoteSavePending && !remoteDragging) {
        updateAdminUserInCache(updated);
        if (selectedPeerId === targetId) {
          setHint(elements.remoteOpacityHint, "", "");
        }
      }
    } catch (error) {
      if (error.status === 401) {
        expireSession("Session expired. Please sign in again.");
        return;
      }
      setHint(
        elements.remoteOpacityHint,
        "Could not update user opacity: " + errorMessage(error, "network error"),
        "error"
      );
      try {
        await refreshAdminUsers();
      } catch (ignore) {
        // Keep local controls when refresh fails.
      }
    } finally {
      remoteSaveInFlight = false;
      renderRemoteOpacity();
      renderAdminUsers();
      renderAdminChatHeader();
      if (remoteSavePending) {
        remoteSavePending = false;
        saveRemoteOpacity();
      }
    }
  }

  function toggleRemoteSync() {
    if (!selectedPeer) {
      return;
    }
    selectedPeer.sync_opacity = !selectedPeer.sync_opacity;
    if (selectedPeer.sync_opacity) {
      selectedPeer.chat_opacity = clampOpacity(selectedPeer.app_opacity, 1);
    }
    const cached = adminUsers.find(function (user) {
      return user.id === selectedPeer.id;
    });
    if (cached) {
      cached.sync_opacity = selectedPeer.sync_opacity;
      cached.chat_opacity = selectedPeer.chat_opacity;
    }
    setHint(elements.remoteOpacityHint, "", "");
    renderRemoteOpacity();
    saveRemoteOpacity();
  }

  function toggleRemoteLock() {
    if (!selectedPeer) {
      return;
    }
    selectedPeer.opacity_locked = !selectedPeer.opacity_locked;
    const cached = adminUsers.find(function (user) {
      return user.id === selectedPeer.id;
    });
    if (cached) {
      cached.opacity_locked = selectedPeer.opacity_locked;
    }
    setHint(elements.remoteOpacityHint, "", "");
    renderRemoteOpacity();
    renderAdminUsers();
    saveRemoteOpacity();
  }

  async function handleUserMessageSubmit(event) {
    event.preventDefault();
    if (sendingMessage || !currentUser || currentUser.role !== "user" || !liveMode) {
      return;
    }
    const message = elements.userMessageInput.value.trim();
    if (!message) {
      elements.userMessageInput.focus();
      return;
    }
    sendingMessage = true;
    updateUserComposer();
    setHint(elements.userMessageHint, "Sending...", "");
    try {
      const payload = await apiRequest("/api/messages", {
        method: "POST",
        body: { message: message }
      });
      if (!payload || payload.ok !== true || !payload.message) {
        throw new Error("Server returned an unexpected response.");
      }
      if (currentUser && currentUser.role === "user") {
        if (mergeThreadMessages([payload.message])) {
          renderThread(true);
        }
        if (elements.userMessageInput.value.trim() === message) {
          elements.userMessageInput.value = "";
        }
        setHint(elements.userMessageHint, "Delivered to admin.", "success");
      }
      setStatus("Online", false);
    } catch (error) {
      if (error.status === 401) {
        expireSession("Session expired. Please sign in again.");
        return;
      }
      setHint(
        elements.userMessageHint,
        "Message not sent: " + errorMessage(error, "network error"),
        "error"
      );
      setStatus("Offline", false);
    } finally {
      sendingMessage = false;
      updateUserComposer();
      if (currentUser && currentUser.role === "user") {
        elements.userMessageInput.focus();
      }
    }
  }

  async function handleAdminMessageSubmit(event) {
    event.preventDefault();
    if (sendingMessage || !currentUser || currentUser.role !== "admin" || !liveMode) {
      return;
    }
    if (!selectedPeer) {
      setHint(elements.adminMessageHint, "Select a user first.", "error");
      return;
    }
    const targetId = selectedPeer.id;
    const targetName = selectedPeer.display_name;
    const message = elements.adminMessageInput.value.trim();
    if (!message) {
      elements.adminMessageInput.focus();
      return;
    }
    sendingMessage = true;
    updateAdminComposer();
    setHint(elements.adminMessageHint, "Sending to " + targetName + "...", "");
    try {
      const payload = await apiRequest("/api/messages", {
        method: "POST",
        body: { to_id: targetId, message: message }
      });
      if (!payload || payload.ok !== true || !payload.message) {
        throw new Error("Server returned an unexpected response.");
      }
      if (selectedPeerId === targetId) {
        if (mergeThreadMessages([payload.message])) {
          renderThread(true);
        }
        if (elements.adminMessageInput.value.trim() === message) {
          elements.adminMessageInput.value = "";
        }
        setHint(
          elements.adminMessageHint,
          "Delivered to " + targetName + ".",
          "success"
        );
      }
      setStatus("Online", false);
    } catch (error) {
      if (error.status === 401) {
        expireSession("Session expired. Please sign in again.");
        return;
      }
      setHint(
        elements.adminMessageHint,
        "Message not sent: " + errorMessage(error, "network error"),
        "error"
      );
      setStatus("Offline", false);
    } finally {
      sendingMessage = false;
      updateAdminComposer();
      if (selectedPeerId === targetId) {
        elements.adminMessageInput.focus();
      }
    }
  }

  function openEditUserForm() {
    if (!selectedPeer) {
      return;
    }
    elements.editDisplayName.value = selectedPeer.display_name;
    elements.editUsername.value = selectedPeer.username;
    elements.editPassword.value = "";
    elements.editUserForm.hidden = false;
    setHint(elements.editUserHint, "", "");
    elements.editDisplayName.focus();
  }

  function closeEditUserForm() {
    elements.editUserForm.hidden = true;
    elements.editPassword.value = "";
    setHint(elements.editUserHint, "", "");
  }

  async function handleEditUserSubmit(event) {
    event.preventDefault();
    if (editUserSaving || !selectedPeer || !liveMode) {
      return;
    }
    const displayName = elements.editDisplayName.value.trim();
    const username = elements.editUsername.value.trim();
    const password = elements.editPassword.value;
    if (!displayName || !username) {
      setHint(elements.editUserHint, "Display name and username are required.", "error");
      return;
    }
    const targetId = selectedPeer.id;
    const body = { display_name: displayName, username: username };
    if (password) {
      body.password = password;
    }
    editUserSaving = true;
    elements.saveEditUserButton.disabled = true;
    elements.saveEditUserButton.textContent = "Saving...";
    setHint(elements.editUserHint, "Saving...", "");
    try {
      const updated = normalizeAdminUser(
        await apiRequest("/api/admin/users/" + encodeURIComponent(targetId), {
          method: "PATCH",
          body: body
        })
      );
      if (!updated) {
        throw new Error("Server returned an unexpected user.");
      }
      adminUsers = adminUsers.map(function (user) {
        return user.id === updated.id ? updated : user;
      });
      if (selectedPeerId === updated.id) {
        selectedPeer = updated;
      }
      closeEditUserForm();
      renderAdminUsers();
      renderAdminChatHeader();
      renderRemoteOpacity();
      renderThread();
      updateAdminComposer();
      setHint(elements.adminMessageHint, "User updated.", "success");
    } catch (error) {
      if (error.status === 401) {
        expireSession("Session expired. Please sign in again.");
        return;
      }
      setHint(
        elements.editUserHint,
        "Could not update user: " + errorMessage(error, "network error"),
        "error"
      );
    } finally {
      editUserSaving = false;
      elements.saveEditUserButton.disabled = false;
      elements.saveEditUserButton.textContent = "Save";
    }
  }

  async function handleRemoveUser() {
    if (!selectedPeer || removingUser || !liveMode) {
      return;
    }
    const peer = selectedPeer;
    if (removeConfirmPeerId !== peer.id) {
      removeConfirmPeerId = peer.id;
      renderAdminChatHeader();
      setHint(
        elements.adminMessageHint,
        "Click Confirm remove again to delete " + peer.display_name + " and their messages.",
        "error"
      );
      return;
    }
    removeConfirmPeerId = null;
    removingUser = true;
    renderAdminChatHeader();
    try {
      await apiRequest("/api/admin/users/" + encodeURIComponent(peer.id), {
        method: "DELETE"
      });
      adminUsers = adminUsers.filter(function (user) {
        return user.id !== peer.id;
      });
      adminUsersSignature = "";
      if (selectedPeerId === peer.id) {
        clearAdminSelection();
      } else {
        renderAdminUsers();
      }
      setHint(elements.adminMessageHint, "User removed.", "success");
      try {
        await refreshAdminUsers();
      } catch (ignore) {
        // The next poll refreshes the user list.
      }
    } catch (error) {
      if (error.status === 401) {
        expireSession("Session expired. Please sign in again.");
        return;
      }
      setHint(
        elements.adminMessageHint,
        "Could not remove user: " + errorMessage(error, "network error"),
        "error"
      );
    } finally {
      removingUser = false;
      renderAdminChatHeader();
      renderAdminUsers();
    }
  }

  async function handleAddUserSubmit(event) {
    event.preventDefault();
    if (addUserSaving || !liveMode) {
      return;
    }
    const displayName = elements.addDisplayName.value.trim();
    const username = elements.addUsername.value.trim();
    const password = elements.addPassword.value;
    if (!displayName || !username || !password) {
      setHint(
        elements.addUserHint,
        "Display name, username, and password are required.",
        "error"
      );
      return;
    }
    addUserSaving = true;
    elements.addUserButton.disabled = true;
    elements.addUserButton.textContent = "Adding...";
    setHint(elements.addUserHint, "Adding user...", "");
    try {
      const created = normalizeAdminUser(
        await apiRequest("/api/admin/users", {
          method: "POST",
          body: {
            display_name: displayName,
            username: username,
            password: password
          }
        })
      );
      if (!created) {
        throw new Error("Server returned an unexpected user.");
      }
      elements.addDisplayName.value = "";
      elements.addUsername.value = "";
      elements.addPassword.value = "";
      adminUsers = adminUsers
        .filter(function (user) {
          return user.id !== created.id;
        })
        .concat(created);
      adminUsersSignature = "";
      renderAdminUsers();
      setHint(elements.addUserHint, "User created.", "success");
      try {
        await refreshAdminUsers();
      } catch (ignore) {
        // The next poll refreshes the user list.
      }
    } catch (error) {
      if (error.status === 401) {
        expireSession("Session expired. Please sign in again.");
        return;
      }
      setHint(
        elements.addUserHint,
        "Could not add user: " + errorMessage(error, "network error"),
        "error"
      );
    } finally {
      addUserSaving = false;
      elements.addUserButton.disabled = false;
      elements.addUserButton.textContent = "Add User";
    }
  }

  function focusChatInput() {
    if (!currentUser) {
      return;
    }
    const input =
      currentUser.role === "admin"
        ? elements.adminMessageInput
        : elements.userMessageInput;
    if (!input || input.disabled) {
      return;
    }
    try {
      input.scrollIntoView({ block: "nearest" });
    } catch (error) {
      // Ignore scrollIntoView support issues.
    }
    input.focus();
  }

  function bindEvents() {
    elements.loginForm.addEventListener("submit", handleLoginSubmit);
    elements.logoutButton.addEventListener("click", handleLogout);
    elements.hideWindowButton.addEventListener("click", function () {
      sendNativeMessage({ type: "hide_window" });
    });
    elements.toggleSizeButton.addEventListener("click", function () {
      sendNativeMessage({ type: "toggle_size" });
    });
    window.addEventListener("hulk-focus-chat", focusChatInput);
    window.addEventListener("storage", handleStorageEvent);

    elements.ownAppOpacity.addEventListener("pointerdown", function () {
      ownDragging = true;
    });
    elements.ownChatOpacity.addEventListener("pointerdown", function () {
      ownDragging = true;
    });
    elements.remoteAppOpacity.addEventListener("pointerdown", function () {
      remoteDragging = true;
    });
    elements.remoteChatOpacity.addEventListener("pointerdown", function () {
      remoteDragging = true;
    });
    window.addEventListener("pointerup", function () {
      ownDragging = false;
      remoteDragging = false;
    });
    window.addEventListener("pointercancel", function () {
      ownDragging = false;
      remoteDragging = false;
    });

    elements.ownAppOpacity.addEventListener("input", function () {
      handleOwnSliderInput("app");
    });
    elements.ownChatOpacity.addEventListener("input", function () {
      handleOwnSliderInput("chat");
    });
    elements.ownAppOpacity.addEventListener("change", function () {
      ownDragging = false;
      saveOwnOpacity();
    });
    elements.ownChatOpacity.addEventListener("change", function () {
      ownDragging = false;
      saveOwnOpacity();
    });
    elements.ownSyncButton.addEventListener("click", toggleOwnSync);

    elements.remoteAppOpacity.addEventListener("input", function () {
      handleRemoteSliderInput("app");
    });
    elements.remoteChatOpacity.addEventListener("input", function () {
      handleRemoteSliderInput("chat");
    });
    elements.remoteAppOpacity.addEventListener("change", function () {
      remoteDragging = false;
      saveRemoteOpacity();
    });
    elements.remoteChatOpacity.addEventListener("change", function () {
      remoteDragging = false;
      saveRemoteOpacity();
    });
    elements.remoteSyncButton.addEventListener("click", toggleRemoteSync);
    elements.remoteLockButton.addEventListener("click", toggleRemoteLock);

    elements.userMessageForm.addEventListener("submit", handleUserMessageSubmit);
    elements.userMessageInput.addEventListener("keydown", function (event) {
      if (event.key === "Enter" && (event.ctrlKey || event.metaKey)) {
        elements.userMessageForm.requestSubmit();
      }
    });
    elements.adminMessageForm.addEventListener("submit", handleAdminMessageSubmit);
    elements.adminMessageInput.addEventListener("keydown", function (event) {
      if (event.key === "Enter" && (event.ctrlKey || event.metaKey)) {
        elements.adminMessageForm.requestSubmit();
      }
    });

    elements.editUserButton.addEventListener("click", openEditUserForm);
    elements.cancelEditUserButton.addEventListener("click", closeEditUserForm);
    elements.editUserForm.addEventListener("submit", handleEditUserSubmit);
    elements.removeUserButton.addEventListener("click", handleRemoveUser);
    elements.addUserForm.addEventListener("submit", handleAddUserSubmit);
  }

  function init() {
    elements.footerNote.textContent =
      APP_NAME +
      " " +
      APP_VERSION +
      " admin & direct messages powered by the live Hulk-Smash backend.";
    bindEvents();

    if (!liveMode) {
      clearSessionState();
      showLoginScreen("Backend URL is not configured.", "error");
      setStatus("Offline", false);
      return;
    }
    if (token) {
      restoreSession();
      return;
    }
    clearSessionState();
    showLoginScreen("", "");
    setStatus("Signed out", false);
  }

  init();
})();
