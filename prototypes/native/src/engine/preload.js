// Stock T3 uses its authenticated socket to obtain the shell. Fetch cannot
// pause WebSocket frames. Hold the reports it normally sends during startup.
(() => {
    const Socket = window.WebSocket;
    const send = Socket.prototype.send;
    const reads = new Set([
        "subscribeServerConfig", "orchestration.subscribeShell", "subscribeServerLifecycle",
        "subscribeProjectClones", "subscribeAuthAccess", "provider.install.subscribe", "provider.auth.subscribe",
    ]);
    const reports = new Set(["preview.reportProfiles", "server.refreshProviders", "server.reportClientActivity"]);
    const metadata = new Set([
        "clientSurface", "clientAppVersion", "clientDeviceType", "clientOs", "clientWebDeployment",
        "clientBrowser", "connectionMethod", "clientDevice", "orchestrationProtocol", "clientCapabilities",
        "frameParts", "ackWindow",
    ]);
    const held = [];
    let failed = false;
    let active = false;
    // Never retry an unknown write on a speculative socket. The host discards
    // this target and opens the normal page without this script on entry.
    const reject = () => {
        failed = true;
        held.length = 0;
    };
    try {
        window.WebSocket = new Proxy(Socket, {
            construct(target, args, ctor) {
                if (active) return Reflect.construct(target, args, ctor);
                try {
                    const url = new URL(args[0], location.href);
                    if (!failed && url.origin.replace(/^ws/, "http") === location.origin &&
                        url.pathname === "/ws" && [...url.searchParams.keys()].every(key => metadata.has(key))) {
                        return Reflect.construct(target, args, ctor);
                    }
                } catch {}
                reject();
                return new EventTarget();
            },
        });
        Socket.prototype.send = function (data) {
            if (active) return send.call(this, data);
            if (failed) return;
            try {
                const msg = JSON.parse(data);
                if (msg._tag === "Ack" || msg._tag === "Ping" ||
                    (msg._tag === "Request" && reads.has(msg.tag))) {
                    return send.call(this, data);
                }
                if (msg._tag === "Request" && reports.has(msg.tag) && held.length < 32) {
                    held.push([this, data]);
                    return;
                }
            } catch {}
            reject();
        };
        window.__superlabActivateCode = activate => {
            if (failed || !activate) return !failed;
            try {
                delete window.__superlabActivateCode;
                window.WebSocket = Socket;
                Socket.prototype.send = send;
                active = true;
                for (const [socket, data] of held) {
                    if (socket.readyState === Socket.OPEN) send.call(socket, data);
                }
                held.length = 0;
                return true;
            } catch {
                reject();
                return false;
            }
        };
    } catch {
        reject();
    }
})();
