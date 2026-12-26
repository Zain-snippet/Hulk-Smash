(function () {
  "use strict";

  const STORAGE_KEY = "hulk-smash-session-v1";
  const APP_NAME = "Hulk-Smash";
  const APP_VERSION = "v0.1.0";
  const API_BASE_URL = "https://hulk-smash-production.up.railway.app";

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
    statusPill: document.querySelector(".status-pill"),
    statusText: document.getElementById("statusText"),
    assistantHeading: document.getElementById("assistant-heading"),
    cardNote: document.getElementById("cardNote"),
    connectionBadge: document.getElementById("connectionBadge"),
    clockTime: document.getElementById("clockTime"),
    clockDate: document.getElementById("clockDate"),
    sessionId: document.getElementById("sessionId"),
    sessionState: document.getElementById("sessionState"),
    sessionStarted: document.getElementById("sessionStarted"),
    sessionElapsed: document.getElementById("sessionElapsed"),
    timeZone: document.getElementById("timeZone"),
    lastChecked: document.getElementById("lastChecked"),
    messageList: document.getElementById("messageList"),
    messageForm: document.getElementById("messageForm"),
    messageInput: document.getElementById("messageInput"),
    messageHint: document.getElementById("messageHint"),
    sendButton: document.getElementById("sendButton"),
    refreshStatus: document.getElementById("refreshStatus"),
    copySummary: document.getElementById("copySummary"),
    newSession: document.getElementById("newSession"),
    actionFeedback: document.getElementById("actionFeedback"),
    footerNote: document.getElementById("footerNote")
  };

  function pad(value) {
    return String(value).padStart(2, "0");
  }

  function createSession() {
    const now = Date.now();
    const suffix = Math.floor(Math.random() * 0xFFFF)
      .toString(16)
      .toUpperCase()
      .padStart(4, "0");
    const stamp = new Date(now).toISOString().slice(0, 10).replace(/-/g, "");
    return {
      id: "HS-" + stamp + "-" + suffix,
      startedAt: now
    };
  }

  function loadSession() {
    try {
      const stored = JSON.parse(window.localStorage.getItem(STORAGE_KEY) || "null");
      if (
        stored &&
        typeof stored.id === "string" &&
        typeof stored.startedAt === "number"
      ) {
        return stored;
      }
    } catch (error) {
      // Ignore unavailable or malformed local storage.
    }
    const session = createSession();
    saveSession(session);
    return session;
  }

  function saveSession(session) {
    try {
      window.localStorage.setItem(STORAGE_KEY, JSON.stringify(session));
    } catch (error) {
      // Session still works in memory when storage is unavailable.
    }
  }

  let session = loadSession();
  let isSending = false;

  function formatTime(date) {
    return date.toLocaleTimeString([], {
      hour: "2-digit",
      minute: "2-digit",
      second: "2-digit"
    });
  }

  function formatDateTime(timestamp) {
    return new Date(timestamp).toLocaleString([], {
      year: "numeric",
      month: "short",
      day: "numeric",
      hour: "2-digit",
      minute: "2-digit"
    });
  }

  function formatElapsed(milliseconds) {
    const totalSeconds = Math.max(0, Math.floor(milliseconds / 1000));
    const hours = Math.floor(totalSeconds / 3600);
    const minutes = Math.floor((totalSeconds % 3600) / 60);
    const seconds = totalSeconds % 60;
    return pad(hours) + ":" + pad(minutes) + ":" + pad(seconds);
  }

  function setStatus(label, checking) {
    elements.statusText.textContent = label;
    elements.statusPill.classList.toggle("is-checking", Boolean(checking));
  }

  function setFeedback(message) {
    elements.actionFeedback.textContent = message;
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

  function applyLiveMode() {
    if (!liveMode) {
      return;
    }
    elements.connectionBadge.textContent = "Live";
    elements.assistantHeading.textContent = "Assistant";
    elements.cardNote.textContent = "This assistant is connected to the live Hulk-Smash backend.";
    elements.messageInput.placeholder = "Write a message for the live assistant...";
    elements.sendButton.textContent = "Send";
    elements.messageHint.textContent = "Messages are sent to the live Hulk-Smash backend.";
    elements.footerNote.textContent = "Static interface on GitHub Pages. Connected to the live Hulk-Smash backend.";
  }

  function setSending(sending) {
    isSending = sending;
    elements.sendButton.disabled = sending;
    elements.sendButton.textContent = sending ? "Sending..." : liveMode ? "Send" : "Send preview";
  }

  function updateClock() {
    const now = new Date();
    elements.clockTime.textContent = formatTime(now);
    elements.clockDate.textContent = now.toLocaleDateString([], {
      weekday: "long",
      year: "numeric",
      month: "long",
      day: "numeric"
    });
    elements.sessionElapsed.textContent = formatElapsed(now.getTime() - session.startedAt);
  }

  function updateSessionInfo() {
    elements.sessionId.textContent = session.id;
    elements.sessionStarted.textContent = formatDateTime(session.startedAt);
    elements.timeZone.textContent =
      Intl.DateTimeFormat().resolvedOptions().timeZone || "Local system time";
    updateClock();
  }

  function appendMessage(role, body) {
    const wrapper = document.createElement("article");
    wrapper.className = "message " + role;

    const meta = document.createElement("div");
    meta.className = "message-meta";
    meta.textContent = (role === "user" ? "You" : APP_NAME) + " · " + formatTime(new Date());

    const text = document.createElement("p");
    text.textContent = body;

    wrapper.appendChild(meta);
    wrapper.appendChild(text);
    elements.messageList.appendChild(wrapper);
    elements.messageList.scrollTop = elements.messageList.scrollHeight;
  }

  function addWelcomeMessages() {
    if (liveMode) {
      appendMessage(
        "assistant",
        "Connected to the live Hulk-Smash backend. Send a message to start a conversation."
      );
      appendMessage(
        "assistant",
        "Replies come from the live server and are kept in its bounded in-memory history."
      );
      return;
    }

    appendMessage(
      "assistant",
      "Welcome to the Hulk-Smash preview. This page is live, and the controls here work locally in your browser."
    );
    appendMessage(
      "assistant",
      "The backend service is not connected yet, so messages in this preview stay in this tab and are not sent anywhere."
    );
  }

  function clearMessages() {
    elements.messageList.replaceChildren();
  }

  function resetSession() {
    session = createSession();
    saveSession(session);
    elements.sessionState.textContent = "Active";
    updateSessionInfo();
    clearMessages();
    addWelcomeMessages();
    setFeedback(liveMode ? "Started a new live session." : "Started a new local session.");
  }

  function copySummary() {
    const summary = [
      APP_NAME + " " + APP_VERSION,
      "Status: " + elements.statusText.textContent,
      "Backend: " + (liveMode ? apiBaseUrl : "Local preview"),
      "Session ID: " + session.id,
      "Started: " + formatDateTime(session.startedAt),
      "Elapsed: " + formatElapsed(Date.now() - session.startedAt),
      "Local time: " + formatTime(new Date()),
      "Time zone: " + elements.timeZone.textContent
    ].join("\n");

    const copied = function () {
      setFeedback("Session summary copied to the clipboard.");
    };
    const fallback = function () {
      const helper = document.createElement("textarea");
      helper.value = summary;
      helper.setAttribute("readonly", "");
      helper.style.position = "fixed";
      helper.style.opacity = "0";
      document.body.appendChild(helper);
      helper.select();
      try {
        document.execCommand("copy");
        setFeedback("Session summary copied to the clipboard.");
      } catch (error) {
        setFeedback("Could not copy automatically. Select the session details above instead.");
      }
      document.body.removeChild(helper);
    };

    if (navigator.clipboard && navigator.clipboard.writeText) {
      navigator.clipboard.writeText(summary).then(copied, fallback);
    } else {
      fallback();
    }
  }

  async function checkLiveHealth() {
    try {
      const result = await fetchJson(
        apiBaseUrl + "/health",
        {
          headers: {
            Accept: "application/json"
          }
        },
        10000
      );
      const response = result.response;
      const payload = result.payload;
      if (!response.ok) {
        throw new Error(parseErrorMessage(payload, "Server returned HTTP " + response.status + "."));
      }
      if (!payload || payload.status !== "ok") {
        throw new Error("Server health check did not return status ok.");
      }
      const service = typeof payload.service === "string" ? payload.service : "hulk-server";
      const version = typeof payload.version === "string" ? " " + payload.version : "";
      setStatus("Online", false);
      elements.lastChecked.textContent = formatTime(new Date());
      setFeedback("Live server healthy: " + service + version + ".");
    } catch (error) {
      const detail = errorMessage(error, "Network request failed.");
      setStatus("Offline", false);
      elements.lastChecked.textContent = formatTime(new Date());
      setFeedback("Live server check failed: " + detail);
    } finally {
      elements.refreshStatus.disabled = false;
    }
  }

  function refreshStatus() {
    setStatus("Checking", true);
    elements.refreshStatus.disabled = true;

    if (liveMode) {
      setFeedback("Checking live server health...");
      checkLiveHealth();
      return;
    }

    setFeedback("Checking local preview status...");
    window.setTimeout(function () {
      setStatus("Online", false);
      elements.lastChecked.textContent = formatTime(new Date());
      elements.refreshStatus.disabled = false;
      setFeedback("Status is Online. This check runs locally in your browser.");
    }, 450);
  }

  function sendLiveMessage(message) {
    const requestSessionId = session.id;
    setSending(true);
    elements.messageHint.textContent = "Sending to the live server...";

    fetchJson(
      apiBaseUrl + "/api/chat",
      {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          Accept: "application/json"
        },
        body: JSON.stringify({
          session_id: requestSessionId,
          message: message
        })
      },
      20000
    )
      .then(function (result) {
        if (requestSessionId !== session.id) {
          return;
        }
        const response = result.response;
        const payload = result.payload;
        if (!response.ok) {
          throw new Error(parseErrorMessage(payload, "Server returned HTTP " + response.status + "."));
        }
        if (!payload || typeof payload.reply !== "string" || !payload.reply.trim()) {
          throw new Error("Server returned an unexpected response.");
        }

        appendMessage("assistant", payload.reply);
        if (typeof payload.history_count === "number") {
          elements.messageHint.textContent =
            "Live server replied. History count: " + payload.history_count + ".";
        } else {
          elements.messageHint.textContent = "Live server replied.";
        }
        setStatus("Online", false);
        elements.lastChecked.textContent = formatTime(new Date());
        setFeedback("Live server round-trip succeeded.");
      })
      .catch(function (error) {
        if (requestSessionId !== session.id) {
          return;
        }
        const detail = errorMessage(error, "Network request failed.");
        appendMessage("assistant", "Live server error: " + detail);
        elements.messageHint.textContent = "Could not reach the live server at " + apiBaseUrl + ".";
        setStatus("Offline", false);
        elements.lastChecked.textContent = formatTime(new Date());
        setFeedback("Live server request failed: " + detail);
      })
      .finally(function () {
        setSending(false);
        if (requestSessionId === session.id) {
          elements.messageInput.focus();
        }
      });
  }

  elements.messageForm.addEventListener("submit", function (event) {
    event.preventDefault();
    if (isSending) {
      return;
    }
    const message = elements.messageInput.value.trim();
    if (!message) {
      elements.messageInput.focus();
      return;
    }

    if (liveMode) {
      appendMessage("user", message);
      elements.messageInput.value = "";
      elements.messageInput.focus();
      sendLiveMessage(message);
      return;
    }

    appendMessage("user", message);
    elements.messageInput.value = "";
    elements.messageInput.focus();
    elements.messageHint.textContent = "Preview only. Nothing is sent to a server.";

    window.setTimeout(function () {
      appendMessage(
        "assistant",
        "Preview received. This is a local placeholder response until the Hulk-Smash backend is connected."
      );
    }, 320);
  });

  elements.messageInput.addEventListener("keydown", function (event) {
    if (event.key === "Enter" && (event.ctrlKey || event.metaKey)) {
      elements.messageForm.requestSubmit();
    }
  });

  elements.refreshStatus.addEventListener("click", refreshStatus);
  elements.copySummary.addEventListener("click", copySummary);
  elements.newSession.addEventListener("click", resetSession);

  elements.lastChecked.textContent = formatTime(new Date());
  updateSessionInfo();
  applyLiveMode();
  addWelcomeMessages();
  if (liveMode) {
    refreshStatus();
  }
  window.setInterval(updateClock, 1000);
})();
