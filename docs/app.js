(function () {
  "use strict";

  const STORAGE_KEY = "hulk-smash-session-v1";
  const APP_NAME = "Hulk-Smash";
  const APP_VERSION = "v0.1.0";

  const elements = {
    statusPill: document.querySelector(".status-pill"),
    statusText: document.getElementById("statusText"),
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
    refreshStatus: document.getElementById("refreshStatus"),
    copySummary: document.getElementById("copySummary"),
    newSession: document.getElementById("newSession"),
    actionFeedback: document.getElementById("actionFeedback")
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
    setFeedback("Started a new local session.");
  }

  function copySummary() {
    const summary = [
      APP_NAME + " " + APP_VERSION,
      "Status: Online",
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

  function refreshStatus() {
    setStatus("Checking", true);
    elements.refreshStatus.disabled = true;
    setFeedback("Checking local preview status...");

    window.setTimeout(function () {
      setStatus("Online", false);
      elements.lastChecked.textContent = formatTime(new Date());
      elements.refreshStatus.disabled = false;
      setFeedback("Status is Online. This check runs locally in your browser.");
    }, 450);
  }

  elements.messageForm.addEventListener("submit", function (event) {
    event.preventDefault();
    const message = elements.messageInput.value.trim();
    if (!message) {
      elements.messageInput.focus();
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
  addWelcomeMessages();
  window.setInterval(updateClock, 1000);
})();
