// Only the signed-in Code metadata document may execute this projection.
// Never send the settings object, provider configuration or credentials to Rust.
({origin, tag, keys, patch}) => new Promise(resolve => {
    if (location.origin !== origin || location.pathname !== "/.well-known/t3/environment" || document.contentType !== "application/json") return resolve(null);
    const ws = new WebSocket('/ws?orchestrationProtocol=2&clientCapabilities=settingsSecretReferences,httpUsageLimitSources&clientSurface=web&connectionMethod=direct');
    const finish = values => {
        clearTimeout(timer);
        ws.close();
        resolve(values);
    };
    const timer = setTimeout(() => finish(null), 4000);
    ws.onerror = ws.onclose = () => finish(null);
    const request = (id, tag, payload) => ws.send(JSON.stringify({_tag:'Request',id,tag,payload,headers:[]}));
    let settings, config;
    ws.onopen = () => {
        request('1',tag,patch ? {patch} : {});
        request('2','server.getConfig',{});
    };
    const clean = value => typeof value==='string' && value.length<=160 && !/[\x00-\x1f\x7f]/.test(value) ? value : '';
    ws.onmessage = event => {
        try {
            const msg = JSON.parse(event.data);
            if (msg._tag !== 'Exit') return;
            if (msg.requestId==='1') {
                if (msg.exit._tag!=='Success') return finish({rejected:true});
                settings=msg.exit.value;
            }
            if (msg.requestId==='2') config=msg.exit.value ?? {};
            if (!settings || !config) return;
            const object = value => value!==null && typeof value==='object' && !Array.isArray(value);
            const array = value => Array.isArray(value) ? value : [];
            const favorites = array(settings.favorites);
            const preferences = settings.providerModelPreferences;
            const models=[], providers=[];
            for (const p of array(config.providers).slice(0,64)) {
                if (!object(p)) continue;
                const instanceId=clean(p.instanceId), provider=clean(p.displayName) || clean(p.driver);
                if (!instanceId || !provider) continue;
                providers.push([provider,!!p.enabled,!!p.installed]);
                for (const m of array(p.models).slice(0,256)) {
                    if (!object(m)) continue;
                    const model=clean(m.slug), name=clean(m.name);
                    if (!model || !name || models.length>=1024) continue;
                    models.push({instanceId,model,label:provider+' · '+name,
                        favorite:favorites.some(f=>f?.provider===instanceId && f.model===model),
                        hidden:array(preferences?.[instanceId]?.hiddenModels).includes(model)});
                }
            }
            const values=keys.map(([path,kind])=>{
                const absent={unavailable:true};
                if (kind==='providers') return Array.isArray(config.providers) && (!config.providers.length || providers.length) ? null : absent;
                const value=path.split('.').reduce((data,key)=>data!=null && Object.hasOwn(data,key) ? data[key] : undefined,settings);
                if (path==='idleCompaction' && value===undefined) {
                    const old=settings.compactIdleThreads;
                    if (typeof old==='boolean') return old ? 'beforeCacheExpires' : 'onReturn';
                    return typeof old==='string' ? clean(old) : absent;
                }
                if (value===undefined) return absent;
                // Stock T3 uses explicit null for installed, empty model lists.
                if (kind==='list' && value===null) return null;
                if (path==='favorites') return Array.isArray(value) && favorites.every(f=>clean(f?.provider) && clean(f?.model)) ? null : absent;
                if (path==='providerModelPreferences') return object(value) && Object.values(value).every(p=>
                    object(p) && (p.hiddenModels===undefined || Array.isArray(p.hiddenModels))) ? null : absent;
                if (kind==='secret') {
                    if (path==='secretProviders') return object(value) ? Object.keys(value).length>0 : absent;
                    return value===null || typeof value==='string' || object(value) ? Boolean(value) : absent;
                }
                if (kind==='toggle') return typeof value==='boolean' ? value : absent;
                if (kind==='text') return typeof value==='string' && clean(value)===value ? value : absent;
                if (value===null) return null;
                if (kind==='model' && clean(value.instanceId) && clean(value.model)) return {instanceId:clean(value.instanceId),model:clean(value.model)};
                if (kind==='scalar') {
                    if (typeof value==='boolean' || Number.isSafeInteger(value)) return value;
                    if (typeof value==='string' && clean(value)===value) return value;
                }
                return absent;
            });
            finish({values,providers,models});
        } catch { finish(null); }
    };
})
