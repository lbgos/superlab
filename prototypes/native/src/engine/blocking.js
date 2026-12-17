async modes => {
    // Use the same messages as uBOL's own options page. The first reply
    // waits for initialization, including the language-specific defaults.
    const send = (what, params) => chrome.runtime.sendMessage({what, ...params});
    const {enabledRulesets} = await send('getCurrentConfig');
    const cookies = 'annoyances-cookies';
    if (!enabledRulesets.includes(cookies)) {
        await send('applyRulesets', {enabledRulesets: [...enabledRulesets, cookies]});
    }
    const applied = await send('setFilteringModeDetails', {modes});
    const lists = await chrome.declarativeNetRequest.getEnabledRulesets();
    return ['easylist', 'easyprivacy', 'ublock-filters', cookies].every(id => lists.includes(id))
        && Object.keys(modes).every(k => modes[k].every(h => applied[k].includes(h)));
}
