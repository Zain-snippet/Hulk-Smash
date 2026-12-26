(function () {
  "use strict";

  const PROFILE_STORAGE_KEY = "hulk-smash-profile-v1";
  const APP_NAME = "Hulk-Smash";
  const APP_VERSION = "v0.1.0";
  const API_BASE_URL = "https://hulk-smash-production.up.railway.app";
  const POLL_INTERVAL_MS = 2000;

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
    profileSummary: document.getElementById("profileSummary"),
    profileAvatar: document.getElementById("profileAvatar"),
    profileSummaryName: document.getElementById("profileSummaryName"),
    profileSummaryHandle: document.getElementById("profileSummaryHandle"),
    profileSummaryNote: document.getElementById("profileSummaryNote"),
    editProfileButton: document.getElementById("editProfileButton"),
    profileForm: document.getElementById("profileForm"),
    profileHeading: document.getElementById("profile-heading"),
    profileModeTag: document.getElementById("profileModeTag"),
    profileName: document.getElementById("profileName"),
    profileHandle: document.getElementById("profileHandle"),
    profileNote: document.getElementById("profileNote"),
    saveProfileButton: document.getElementById("saveProfileButton"),
    cancelProfileButton: document.getElementById("cancelProfileButton"),
    profileHint: document.getElementById("profileHint"),
    backButton: document.getElementById("backButton"),
    chatPeerAvatar: document.getElementById("chatPeerAvatar"),
    chatHeading: document.getElementById("chatHeading"),
    chatPeerMeta: document.getElementById("chatPeerMeta"),
    chatPeerStatus: document.getElementById("chatPeerStatus"),
    messageList: document.getElementById("messageList"),
    messageForm: document.getElementById("messageForm"),
    messageInput: document.getElementById("messageInput"),
    messageHint: document.getElementById("messageHint"),
    sendButton: document.getElementById("sendButton"),
    peopleCount: document.getElementById("peopleCount"),
    peopleList: document.getElementById("peopleList"),
    syncNote: document.getElementById("syncNote"),
    footerNote: document.getElementById("footerNote")
  };

  let profile = loadProfile();
  let editingProfile = false;
  let profileSaving = false;
  let profileSynced = false;
  let profileSyncInFlight = false;
  let users = [];
  let usersLoaded = false;
  let usersRequestInFlight = false;
  let activePeerId = null;
  let activePeerCache = null;
  let activeMessages = [];
  let activeLastMessageId = 0;
  let renderedMessageIds = new Set();
  let messagesSignature = "";
  let messagesRequestInFlight = false;
  let heartbeatInFlight = false;
  let pollInFlight = false;
  let isSending = false;
  let peopleSignature = "";

  function normalizeProfile(raw) {
    if (!raw || typeof raw.user_id !== "string" || !raw.user_id.trim()) {
      return null;
    }
    if (typeof raw.name !== "string" || !raw.name.trim()) {
      return null;
    }
    return {
      user_id: raw.user_id.trim(),
      name: raw.name.trim(),
      handle: typeof raw.handle === "string" ? raw.handle.trim() : "",
      note: typeof raw.note === "string" ? raw.note.trim() : ""
    };
  }

  function loadProfile() {
    try {
      const stored = JSON.parse(window.localStorage.getItem(PROFILE_STORAGE_KEY) || "null");
      return normalizeProfile(stored);
    } catch (error) {
      return null;
    }
  }

  function saveProfile(nextProfile) {
    try {
      window.localStorage.setItem(PROFILE_STORAGE_KEY, JSON.stringify(nextProfile));
    } catch (error) {
      // Profile still works in memory when storage is unavailable.
    }
  }

  function normalizeUser(raw) {
    if (!raw || typeof raw.user_id !== "string" || !raw.user_id.trim()) {
      return null;
    }
    if (typeof raw.name !== "string" || !raw.name.trim()) {
      return null;
    }
    return {
      user_id: raw.user_id.trim(),
      name: raw.name.trim(),
      handle: typeof raw.handle === "string" ? raw.handle.trim() : "",
      note: typeof raw.note === "string" ? raw.note.trim() : "",
      online: Boolean(raw.online)
    };
  }

  function normalizeMessage(raw) {
    if (!raw || typeof raw.id !== "number" || !Number.isFinite(raw.id)) {
      return null;
    }
    if (typeof raw.from_id !== "string" || typeof raw.to_id !== "string") {
      return null;
    }
    if (typeof raw.message !== "string") {
      return null;
    }
    return {
      id: raw.id,
      from_id: raw.from_id,
      to_id: raw.to_id,
      message: raw.message,
      timestamp: typeof raw.timestamp === "string" ? raw.timestamp : ""
    };
  }

  function pad(value) {
    return String(value).padStart(2, "0");
  }

  function formatClockTime(date) {
    return date.toLocaleTimeString([], {
      hour: "2-digit",
      minute: "2-digit",
      second: "2-digit"
    });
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

  function formatHandle(handle) {
    const value = String(handle || "").trim();
    if (!value) {
      return "";
    }
    return value.charAt(0) === "@" ? value : "@" + value;
  }

  function setStatus(label, checking) {
    elements.statusText.textContent = label;
    elements.statusPill.classList.toggle("is-checking", Boolean(checking));
    elements.statusPill.classList.toggle("is-offline", !checking && label === "Offline");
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

  function fillProfileForm(source) {
    elements.profileName.value = source ? source.name : "";
    elements.profileHandle.value = source ? source.handle : "";
    elements.profileNote.value = source ? source.note : "";
  }

  function updateProfileSummary() {
    if (!profile) {
      return;
    }
    elements.profileAvatar.textContent = initials(profile.name);
    elements.profileSummaryName.textContent = profile.name;
    elements.profileSummaryHandle.textContent = formatHandle(profile.handle) || "No handle";
    elements.profileSummaryNote.textContent = profile.note || "No note";
  }

  function renderProfile() {
    const hasProfile = Boolean(profile);
    const showForm = !hasProfile || editingProfile;
    elements.profileSummary.hidden = showForm;
    elements.profileForm.hidden = !showForm;

    if (showForm) {
      elements.profileHeading.textContent = hasProfile ? "Edit your profile" : "Set up your profile";
      elements.profileModeTag.textContent = hasProfile ? "Editing" : "New profile";
      elements.saveProfileButton.textContent = hasProfile ? "Save changes" : "Save profile";
      elements.cancelProfileButton.hidden = !hasProfile;
    } else {
      updateProfileSummary();
    }
  }

  function getOtherUsers() {
    return users
      .filter(function (user) {
        return !profile || user.user_id !== profile.user_id;
      })
      .slice()
      .sort(function (left, right) {
        const onlineDifference = Number(right.online) - Number(left.online);
        if (onlineDifference !== 0) {
          return onlineDifference;
        }
        const byName = left.name.localeCompare(right.name, undefined, { sensitivity: "base" });
        if (byName !== 0) {
          return byName;
        }
        return left.user_id.localeCompare(right.user_id);
      });
  }

  function appendPeopleEmpty(text) {
    const empty = document.createElement("p");
    empty.className = "people-empty";
    empty.textContent = text;
    elements.peopleList.appendChild(empty);
  }

  function renderPeople() {
    const others = getOtherUsers();
    const onlineCount = others.filter(function (user) {
      return user.online;
    }).length;
    elements.peopleCount.textContent = onlineCount + " online";

    const signature = JSON.stringify({
      loaded: usersLoaded,
      self: profile ? profile.user_id : "",
      active: activePeerId,
      live: liveMode,
      others: others.map(function (user) {
        return [user.user_id, user.name, user.handle, user.note, user.online];
      })
    });
    if (signature === peopleSignature) {
      return;
    }
    peopleSignature = signature;
    elements.peopleList.replaceChildren();

    if (!liveMode) {
      appendPeopleEmpty("Backend URL is not configured.");
      return;
    }
    if (!usersLoaded) {
      appendPeopleEmpty("Loading people...");
      return;
    }
    if (others.length === 0) {
      appendPeopleEmpty(
        profile
          ? "No one else has registered yet. Share the page with a friend."
          : "No one has registered yet."
      );
      return;
    }

    for (const user of others) {
      const button = document.createElement("button");
      button.type = "button";
      button.className = "person-item" + (activePeerId === user.user_id ? " is-active" : "");
      if (activePeerId === user.user_id) {
        button.setAttribute("aria-current", "true");
      }

      const avatar = document.createElement("span");
      avatar.className = "avatar";
      avatar.setAttribute("aria-hidden", "true");
      avatar.textContent = initials(user.name);

      const main = document.createElement("span");
      main.className = "person-main";

      const top = document.createElement("span");
      top.className = "person-top";

      const name = document.createElement("span");
      name.className = "person-name";
      name.textContent = user.name;

      const handle = document.createElement("span");
      handle.className = "person-handle";
      handle.textContent = formatHandle(user.handle) || "No handle";

      top.appendChild(name);
      top.appendChild(handle);

      const note = document.createElement("span");
      note.className = "person-note";
      note.textContent = user.note || "No note";

      const presence = document.createElement("span");
      presence.className = "presence";

      const dot = document.createElement("span");
      dot.className = "presence-dot" + (user.online ? " online" : "");
      dot.setAttribute("aria-hidden", "true");

      const presenceLabel = document.createElement("span");
      presenceLabel.textContent = user.online ? "Online" : "Offline";

      presence.appendChild(dot);
      presence.appendChild(presenceLabel);

      main.appendChild(top);
      main.appendChild(note);
      main.appendChild(presence);
      button.appendChild(avatar);
      button.appendChild(main);
      button.addEventListener("click", function () {
        openPeer(user.user_id);
      });
      elements.peopleList.appendChild(button);
    }
  }

  function updateMessageHintDefault() {
    if (!liveMode) {
      setHint(elements.messageHint, "Backend URL is not configured.", "error");
    } else if (!profile) {
      setHint(elements.messageHint, "Save your profile to start messaging.", "");
    } else if (!activePeerCache) {
      setHint(elements.messageHint, "Choose someone from the People directory first.", "");
    } else {
      setHint(elements.messageHint, "Private chat with " + activePeerCache.name + ".", "");
    }
  }

  function renderChatHeader() {
    const peer = activePeerCache;
    if (!activePeerId || !peer) {
      elements.backButton.hidden = true;
      elements.chatPeerAvatar.hidden = true;
      elements.chatPeerStatus.hidden = true;
      elements.chatHeading.textContent = "Direct messages";
      elements.chatPeerMeta.textContent = profile
        ? "Choose a person from the People directory."
        : "Set up your profile, then choose someone to chat with.";
      elements.messageInput.disabled = true;
      elements.messageInput.placeholder = "Select a person to start chatting...";
      elements.sendButton.disabled = true;
      return;
    }

    elements.backButton.hidden = false;
    elements.chatPeerAvatar.hidden = false;
    elements.chatPeerAvatar.textContent = initials(peer.name);
    elements.chatHeading.textContent = peer.name;
    const handle = formatHandle(peer.handle);
    const metaParts = [];
    if (handle) {
      metaParts.push(handle);
    }
    if (peer.note) {
      metaParts.push(peer.note);
    }
    elements.chatPeerMeta.textContent = metaParts.length ? metaParts.join(" · ") : "Direct 1-on-1 chat";
    elements.chatPeerStatus.hidden = false;
    elements.chatPeerStatus.textContent = peer.online ? "Online" : "Offline";
    elements.chatPeerStatus.classList.toggle("is-online", Boolean(peer.online));
    elements.messageInput.disabled = !liveMode || !profile;
    elements.messageInput.placeholder = "Write a message to " + peer.name + "...";
    elements.sendButton.disabled = !liveMode || !profile || isSending;
  }

  function renderMessages() {
    const signature = JSON.stringify({
      self: profile ? profile.user_id : "",
      peer: activePeerCache ? activePeerCache.user_id : "",
      ids: activeMessages.map(function (message) {
        return message.id;
      })
    });
    if (signature === messagesSignature) {
      return;
    }
    messagesSignature = signature;
    elements.messageList.replaceChildren();

    if (!profile) {
      appendEmptyState("Create your profile above to start sending direct messages.");
      return;
    }
    if (!activePeerCache) {
      appendEmptyState("Select a person from the People directory to open a private 1-on-1 chat.");
      return;
    }
    if (activeMessages.length === 0) {
      appendEmptyState("No messages yet. Say hello to " + activePeerCache.name + ".");
      return;
    }

    for (const message of activeMessages) {
      const own = message.from_id === profile.user_id;
      const wrapper = document.createElement("article");
      wrapper.className = "message " + (own ? "user" : "peer");

      const meta = document.createElement("div");
      meta.className = "message-meta";
      const senderName = own ? "You" : activePeerCache.name || "Peer";
      const time = formatMessageTime(message.timestamp);
      meta.textContent = time ? senderName + " · " + time : senderName;

      const text = document.createElement("p");
      text.textContent = message.message;

      wrapper.appendChild(meta);
      wrapper.appendChild(text);
      elements.messageList.appendChild(wrapper);
    }
    elements.messageList.scrollTop = elements.messageList.scrollHeight;
  }

  function appendEmptyState(text) {
    const empty = document.createElement("p");
    empty.className = "empty-state";
    empty.textContent = text;
    elements.messageList.appendChild(empty);
  }

  function setSending(sending) {
    isSending = sending;
    elements.sendButton.disabled = sending || !liveMode || !profile || !activePeerCache;
    elements.sendButton.textContent = sending ? "Sending..." : "Send";
  }

  function mergeActiveMessages(incoming) {
    let changed = false;
    for (const raw of incoming) {
      const message = normalizeMessage(raw);
      if (!message || renderedMessageIds.has(message.id)) {
        continue;
      }
      renderedMessageIds.add(message.id);
      activeMessages.push(message);
      changed = true;
    }
    if (changed) {
      activeMessages.sort(function (left, right) {
        return left.id - right.id;
      });
    }
    return changed;
  }

  function openPeer(userId) {
    if (!profile) {
      setHint(elements.profileHint, "Save your profile before starting a chat.", "error");
      if (!elements.profileForm.hidden) {
        elements.profileName.focus();
      }
      return;
    }
    const found = users.find(function (user) {
      return user.user_id === userId;
    });
    if (!found) {
      return;
    }
    if (activePeerId !== userId) {
      activePeerId = userId;
      activeMessages = [];
      activeLastMessageId = 0;
      renderedMessageIds = new Set();
      messagesSignature = "";
    }
    activePeerCache = found;
    renderChatHeader();
    renderMessages();
    renderPeople();
    updateMessageHintDefault();
    elements.messageInput.focus();
    if (liveMode) {
      fetchActiveMessages();
    }
  }

  function closePeer() {
    activePeerId = null;
    activePeerCache = null;
    activeMessages = [];
    activeLastMessageId = 0;
    renderedMessageIds = new Set();
    messagesSignature = "";
    renderChatHeader();
    renderMessages();
    renderPeople();
    updateMessageHintDefault();
  }

  async function registerProfile(profileData) {
    if (!liveMode) {
      throw new Error("Backend URL is not configured.");
    }
    const payload = {
      name: profileData.name,
      handle: profileData.handle || "",
      note: profileData.note || ""
    };
    if (profileData.user_id) {
      payload.user_id = profileData.user_id;
    }
    const result = await fetchJson(
      apiBaseUrl + "/api/users/register",
      {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          Accept: "application/json"
        },
        body: JSON.stringify(payload)
      },
      15000
    );
    if (!result.response.ok) {
      throw new Error(
        parseErrorMessage(result.payload, "Server returned HTTP " + result.response.status + ".")
      );
    }
    const saved = normalizeProfile(result.payload);
    if (!saved) {
      throw new Error("Server returned an unexpected profile.");
    }
    return saved;
  }

  async function syncProfileSilently() {
    if (!liveMode || !profile || profileSyncInFlight) {
      return false;
    }
    profileSyncInFlight = true;
    try {
      const saved = await registerProfile(profile);
      profile = saved;
      profileSynced = true;
      saveProfile(profile);
      if (!editingProfile) {
        updateProfileSummary();
      }
      setStatus("Online", false);
      return true;
    } catch (error) {
      profileSynced = false;
      setStatus("Offline", false);
      return false;
    } finally {
      profileSyncInFlight = false;
    }
  }

  async function refreshUsers() {
    if (!liveMode || usersRequestInFlight) {
      return false;
    }
    usersRequestInFlight = true;
    try {
      const result = await fetchJson(
        apiBaseUrl + "/api/users",
        {
          headers: {
            Accept: "application/json"
          }
        },
        10000
      );
      if (!result.response.ok) {
        throw new Error(
          parseErrorMessage(result.payload, "Server returned HTTP " + result.response.status + ".")
        );
      }
      const raw = result.payload;
      const list = Array.isArray(raw)
        ? raw
        : raw && Array.isArray(raw.users)
          ? raw.users
          : null;
      if (!list) {
        throw new Error("Server returned an unexpected user directory.");
      }
      users = list.map(normalizeUser).filter(Boolean);
      usersLoaded = true;

      if (profile && profileSynced) {
        const selfPresent = users.some(function (user) {
          return user.user_id === profile.user_id;
        });
        if (!selfPresent && !profileSyncInFlight) {
          syncProfileSilently();
        }
      }

      if (activePeerId) {
        const found = users.find(function (user) {
          return user.user_id === activePeerId;
        });
        if (found) {
          activePeerCache = found;
        } else if (activePeerCache) {
          activePeerCache = Object.assign({}, activePeerCache, { online: false });
        }
        renderChatHeader();
      }

      renderPeople();
      elements.syncNote.textContent = "Updated " + formatClockTime(new Date());
      setStatus("Online", false);
      return true;
    } catch (error) {
      setStatus("Offline", false);
      elements.syncNote.textContent = "Sync failed: " + errorMessage(error, "network error");
      return false;
    } finally {
      usersRequestInFlight = false;
    }
  }

  async function fetchActiveMessages() {
    if (!liveMode || !profile || !activePeerId || !activePeerCache || messagesRequestInFlight) {
      return false;
    }
    messagesRequestInFlight = true;
    const peerId = activePeerCache.user_id;
    const userId = profile.user_id;
    const afterId = activeLastMessageId;
    try {
      const url =
        apiBaseUrl +
        "/api/messages?user_id=" +
        encodeURIComponent(userId) +
        "&peer_id=" +
        encodeURIComponent(peerId) +
        "&after_id=" +
        encodeURIComponent(String(afterId));
      const result = await fetchJson(
        url,
        {
          headers: {
            Accept: "application/json"
          }
        },
        10000
      );
      if (!result.response.ok) {
        throw new Error(
          parseErrorMessage(result.payload, "Server returned HTTP " + result.response.status + ".")
        );
      }
      if (
        !profile ||
        !activePeerCache ||
        activePeerCache.user_id !== peerId ||
        profile.user_id !== userId
      ) {
        return false;
      }
      const raw = result.payload;
      const list = raw && Array.isArray(raw.messages) ? raw.messages : null;
      if (!list) {
        throw new Error("Server returned an unexpected message list.");
      }
      let maxId = afterId;
      for (const item of list) {
        if (item && typeof item.id === "number" && item.id > maxId) {
          maxId = item.id;
        }
      }
      activeLastMessageId = maxId;
      if (mergeActiveMessages(list)) {
        renderMessages();
      }
      setStatus("Online", false);
      return true;
    } catch (error) {
      setStatus("Offline", false);
      return false;
    } finally {
      messagesRequestInFlight = false;
    }
  }

  async function sendHeartbeat() {
    if (!liveMode || !profile || activePeerId || heartbeatInFlight) {
      return false;
    }
    heartbeatInFlight = true;
    try {
      const url =
        apiBaseUrl +
        "/api/messages?user_id=" +
        encodeURIComponent(profile.user_id) +
        "&after_id=0";
      const result = await fetchJson(
        url,
        {
          headers: {
            Accept: "application/json"
          }
        },
        10000
      );
      if (!result.response.ok) {
        throw new Error(
          parseErrorMessage(result.payload, "Server returned HTTP " + result.response.status + ".")
        );
      }
      setStatus("Online", false);
      return true;
    } catch (error) {
      setStatus("Offline", false);
      return false;
    } finally {
      heartbeatInFlight = false;
    }
  }

  async function pollTick() {
    if (!liveMode || pollInFlight) {
      return;
    }
    pollInFlight = true;
    try {
      if (profile && !profileSynced) {
        await syncProfileSilently();
      }
      const tasks = [refreshUsers()];
      if (profile) {
        if (activePeerId && activePeerCache) {
          tasks.push(fetchActiveMessages());
        } else {
          tasks.push(sendHeartbeat());
        }
      }
      await Promise.all(tasks);
    } finally {
      pollInFlight = false;
    }
  }

  elements.profileForm.addEventListener("submit", async function (event) {
    event.preventDefault();
    if (profileSaving) {
      return;
    }
    const name = elements.profileName.value.trim();
    const handle = elements.profileHandle.value.trim();
    const note = elements.profileNote.value.trim();
    if (!name) {
      setHint(elements.profileHint, "Name is required.", "error");
      elements.profileName.focus();
      return;
    }
    if (!liveMode) {
      setHint(elements.profileHint, "Backend URL is not configured.", "error");
      return;
    }

    profileSaving = true;
    elements.saveProfileButton.disabled = true;
    elements.saveProfileButton.textContent = "Saving...";
    setHint(elements.profileHint, "Saving profile...", "");

    try {
      const data = { name: name, handle: handle, note: note };
      if (profile && profile.user_id) {
        data.user_id = profile.user_id;
      }
      const saved = await registerProfile(data);
      const isNewUser = !profile || profile.user_id !== saved.user_id;
      profile = saved;
      profileSynced = true;
      saveProfile(profile);
      editingProfile = false;
      fillProfileForm(profile);
      renderProfile();
      updateProfileSummary();
      setHint(elements.profileHint, isNewUser ? "Profile created." : "Profile updated.", "success");
      setStatus("Online", false);
      if (isNewUser) {
        closePeer();
      } else {
        renderChatHeader();
        renderPeople();
      }
      await refreshUsers();
      if (activePeerId) {
        await fetchActiveMessages();
      } else {
        await sendHeartbeat();
      }
    } catch (error) {
      setHint(
        elements.profileHint,
        "Could not save profile: " + errorMessage(error, "network error"),
        "error"
      );
      setStatus("Offline", false);
    } finally {
      profileSaving = false;
      elements.saveProfileButton.disabled = false;
      elements.saveProfileButton.textContent = profile ? "Save changes" : "Save profile";
    }
  });

  elements.editProfileButton.addEventListener("click", function () {
    if (!profile) {
      return;
    }
    editingProfile = true;
    fillProfileForm(profile);
    setHint(elements.profileHint, "", "");
    renderProfile();
    elements.profileName.focus();
  });

  elements.cancelProfileButton.addEventListener("click", function () {
    if (!profile) {
      return;
    }
    editingProfile = false;
    setHint(elements.profileHint, "", "");
    renderProfile();
    updateProfileSummary();
    elements.editProfileButton.focus();
  });

  elements.messageForm.addEventListener("submit", async function (event) {
    event.preventDefault();
    if (isSending) {
      return;
    }
    if (!profile) {
      setHint(elements.messageHint, "Save your profile first.", "error");
      return;
    }
    if (!activePeerCache || !activePeerId) {
      setHint(elements.messageHint, "Choose someone from the People directory first.", "error");
      return;
    }
    if (!liveMode) {
      setHint(elements.messageHint, "Backend URL is not configured.", "error");
      return;
    }
    const message = elements.messageInput.value.trim();
    if (!message) {
      elements.messageInput.focus();
      return;
    }

    const fromId = profile.user_id;
    const peerId = activePeerCache.user_id;
    const peerName = activePeerCache.name;
    setSending(true);
    setHint(elements.messageHint, "Sending to " + peerName + "...", "");

    try {
      const result = await fetchJson(
        apiBaseUrl + "/api/chat",
        {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            Accept: "application/json"
          },
          body: JSON.stringify({
            from_id: fromId,
            to_id: peerId,
            message: message
          })
        },
        20000
      );
      if (!result.response.ok) {
        throw new Error(
          parseErrorMessage(result.payload, "Server returned HTTP " + result.response.status + ".")
        );
      }
      const payload = result.payload;
      if (!payload || payload.ok !== true || !payload.message) {
        throw new Error("Server returned an unexpected response.");
      }
      if (activePeerId === peerId && activePeerCache && activePeerCache.user_id === peerId) {
        if (mergeActiveMessages([payload.message])) {
          renderMessages();
        }
        if (elements.messageInput.value.trim() === message) {
          elements.messageInput.value = "";
        }
        setHint(elements.messageHint, "Delivered to " + peerName + ".", "success");
        await fetchActiveMessages();
      }
      setStatus("Online", false);
    } catch (error) {
      setHint(
        elements.messageHint,
        "Message not sent: " + errorMessage(error, "network error"),
        "error"
      );
      setStatus("Offline", false);
    } finally {
      setSending(false);
      if (activePeerCache && activePeerCache.user_id === peerId) {
        elements.messageInput.focus();
      }
    }
  });

  elements.messageInput.addEventListener("keydown", function (event) {
    if (event.key === "Enter" && (event.ctrlKey || event.metaKey)) {
      elements.messageForm.requestSubmit();
    }
  });

  elements.backButton.addEventListener("click", closePeer);

  function init() {
    fillProfileForm(profile);
    renderProfile();
    if (profile) {
      updateProfileSummary();
    }
    renderChatHeader();
    renderMessages();
    renderPeople();
    updateMessageHintDefault();

    if (!liveMode) {
      setStatus("Offline", false);
      elements.syncNote.textContent = "Backend URL is not configured.";
      setHint(elements.profileHint, "Backend URL is not configured.", "error");
      elements.footerNote.textContent = "Backend URL is not configured.";
      return;
    }

    elements.footerNote.textContent =
      APP_NAME + " " + APP_VERSION + " direct messages powered by the live backend.";
    setStatus("Checking", true);
    pollTick();
    window.setInterval(pollTick, POLL_INTERVAL_MS);
  }

  init();
})();
