// Only injected for screencasts. They contain page pixels but cannot
// display Chromium's authenticator sheet. Use the native alert bridge once
// per document for interactive requests. Keep autofill probes quiet.
(() => {
    if (!self.PublicKeyCredential || !self.CredentialsContainer ||
        !['http:', 'https:'].includes(location.protocol)) return;

    const pk = PublicKeyCredential;
    pk.isConditionalMediationAvailable = async () => false;
    pk.isUserVerifyingPlatformAuthenticatorAvailable = async () => false;
    if (pk.getClientCapabilities) {
        const capabilities = pk.getClientCapabilities.bind(pk);
        pk.getClientCapabilities = async () => ({
            ...await capabilities(), conditionalGet: false, conditionalCreate: false,
            hybridTransport: false, passkeyPlatformAuthenticator: false, userVerifyingPlatformAuthenticator: false
        });
    }
    const notify = self.alert.bind(self);
    let explained = false;
    const methods = CredentialsContainer.prototype;
    for (const name of ['get', 'create']) {
        const request = methods[name];
        methods[name] = async function(options) {
            if (!options?.publicKey || options.signal?.aborted) return request.apply(this, arguments);
            const message = 'Passkeys need Wayland. Use a regular tab and set Browser drawing to Direct.';
            // An embedded sign-in probe must not hold the whole tab behind
            // a modal. Explain an explicit request from a clicked frame.
            if (!explained && (self === top || navigator.userActivation.isActive) &&
                !['conditional', 'silent'].includes(options.mediation)) {
                explained = true;
                notify(message);
            }
            throw new DOMException(message, 'NotAllowedError');
        };
    }
})();
