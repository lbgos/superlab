//! Paths are an explicit allowlist, never discovered from a server response.
use super::{
    catalog::Group::{self, *},
    connected::{
        Kind::{self, *},
        Row,
    },
};
macro_rules! rows {
    ($($group:ident { $($id:literal,$label:literal,$aliases:literal,$key:literal,$kind:expr;)* })*)=>{
        &[$($(Row{id:$id,label:$label,aliases:$aliases,key:$key,group:$group,kind:$kind},)*)*]
    }
}
pub(super) const GROUPS: &[(Group, &str)] = &[
    (Models, "Providers and models"),
    (Threads, "Threads"),
    (Git, "Git and projects"),
    (Speech, "T3 speech"),
    (Background, "Background activity"),
    (Environment, "T3 appearance"),
    (Access, "Access"),
];

const KEEP: Kind =
    Retention(&[("null", "Forever"), ("7", "7 days"), ("30", "30 days"), ("90", "90 days"), ("365", "1 year")]);
const INTERVAL: Kind =
    Choice(&[("0", "Off"), ("30000", "30 s"), ("60000", "1 min"), ("300000", "5 min"), ("900000", "15 min")]);
pub(super) const ROWS: &[Row] = rows! {
 Remote {
    "checks","Provider update checks","code updates|t3 updates","enableProviderUpdateChecks",Toggle;
    "awake","Keep awake during work","prevent sleep|code awake","keepAwakeWhileAgentsWork",Toggle;
    "continue","Continue after server updates","resume threads|restart code","continueThreadsAfterServerUpdate",Toggle;
    "fast","Fast worktree checkout","speed up checkout","fastWorktreeCheckout",Toggle;
    "key","OpenAI speech key","speech secret|code credentials","cloudSpeechCredentials.openai",Secret;
 }
 Models {
    "providers","Providers","code providers|agent providers","providerInstances",Providers;
    "default-model","Default model","code model|default provider|agent model","defaultModelSelection",Model;
    "fallback","Fallback model","backup model","fallbackModelSelection",Model;
    "favorite","Favorite models","star model|favourites","favorites",Favorite;
    "hidden","Hidden models","show model|hide model","providerModelPreferences",Hidden;
    "generator","Text generation model","title model","textGenerationModelSelection",Model;
    "writer","Git writing model","commit model","sourceControlWriterModelSelection",Model;
    "review-model","Review guide model","review model","reviewGuideModelSelection",Model;
 }
 Threads {
    "stream","Stream responses","streaming","responseStreamingMode",Choice(&[("paragraph","Paragraph"),("turn","Turn")]);
    "feedback","Agent feedback","feedback mode","agentFeedback.mode",Choice(&[("off","Off"),("on-request","On request"),("auto","Automatic")]);
    "auto-settle","Settle idle threads","archive after","sidebarAutoSettleAfterDays",Choice(&[("null","Never"),("1","1 day"),("3","3 days"),("7","7 days"),("14","14 days"),("30","30 days"),("90","90 days")]);
    "settle-merge","Settle after merge","archive merged threads","sidebarAutoSettleOnMerge",Toggle;
    "keep-pr","Keep threads with pull requests","keep pr","sidebarAutoSettleKeepPullRequests",Toggle;
    "compact","Compact idle threads","context compaction","idleCompaction",Choice(&[("onReturn","On return"),("beforeCacheExpires","Before cache expires"),("off","Never")]);
    "background-compact","Compact in background","background compaction","backgroundCompactionEnabled",Toggle;
    "snooze","Snooze rate-limited threads","quota snooze","snoozeLimitedThreads",Toggle;
    "resume-limited","Resume after rate limits","auto resume","autoResumeLimitedThreads",Toggle;
    "hide-tagged","Hide tagged threads","hide tags","hideTaggedThreads",Toggle;
    "thread-groups","Thread groups","group chats","threadGroupsEnabled",Toggle;
    "workflows","Workflows","workflow editor","workflowsEnabled",Toggle;
    "kept","Skipped workflow runs","workflow history","workflowSkippedRunsKept",Retention(&[("0","None"),("100","100"),("500","500"),("1000","1,000"),("10000","10,000")]);
    "suggestions","Prompt suggestions","suggest prompts","promptSuggestionsEnabled",Toggle;
 }
 Git {
    "thread-environment","New threads","local worktree","defaultThreadEnvMode",Choice(&[("null","Default"),("local","Local"),("worktree","Worktree")]);
    "from-origin","Branch from origin","new worktrees","newWorktreesStartFromOrigin",Toggle;
    "submodules","Worktree submodules","recursive checkout","worktreeSubmodules",Choice(&[("null","Default"),("none","None"),("top-level","Top level"),("recursive","Recursive")]);
    "auto-pull","Pull automatically","auto pull","defaultAutoPull",Toggle;
    "clone-layout","GHQ clone layout","clone folders","ghqCloneLayout",Toggle;
    "worktrees-folder","Worktree folder","worktree directory","worktreesDirectory",Text;
    "projects-folder","Projects folder","clone directory","addProjectBaseDirectory",Text;
    "prefix","Branch prefix","branch name prefix","branchNamePrefix",Text;
    "naming","Branch names","branch naming","branchNamingMode",Choice(&[("static","Static"),("semantic","Semantic"),("custom","Custom")]);
    "credits","Remove agent credits on merge","remove attribution","removeAgentCreditsOnMerge",Toggle;
    "style","Git writing style","conventional commits","sourceControlWritingStyle.mode",Choice(&[("repo_conventions","Repository"),("conventional_commits","Conventional commits"),("custom","Custom")]);
    "templates","Follow pull request templates","pr templates","sourceControlWritingStyle.followChangeRequestTemplates",Toggle;
    "guides","Review guides","review instructions","reviewGuidesEnabled",Toggle;
    "merge-method","Merge method","squash|rebase","pullRequestMergeMethod",Choice(&[("null","Default"),("merge","Merge"),("squash","Squash"),("rebase","Rebase"),("fast-forward","Fast forward")]);
 }
 Speech {
    "speech-model","Speech cleanup model","post processing model","speechPostProcessingModelSelection",Model;
    "acceleration","Speech acceleration","cpu speech","speechAcceleration",Choice(&[("auto","Automatic"),("cpu","CPU")]);
    "unload","Unload speech model","speech timeout","speechModelUnloadTimeout",Choice(&[("immediately","Immediately"),("min_2","2 min"),("min_5","5 min"),("min_10","10 min"),("min_15","15 min"),("hour_1","1 hour"),("never","Never")]);
    "xai-key","xAI speech key","xai credentials","cloudSpeechCredentials.xai",Secret;
    "router-key","OpenRouter speech key","openrouter credentials","cloudSpeechCredentials.openrouter",Secret;
    "eleven-key","ElevenLabs speech key","elevenlabs credentials","cloudSpeechCredentials.elevenlabs",Secret;
 }
 Background {
    "usage-keep","Usage history","usage retention","usageHistoryRetentionDays",Retention(&[("7","7 days"),("30","30 days"),("92","92 days"),("365","1 year"),("unlimited","Forever")]);
    "logs-keep","Server logs","log retention","storageCleanup.logsAfterDays",KEEP;
    "artifacts-keep","Browser artifacts","capture retention","storageCleanup.browserArtifactsAfterDays",KEEP;
    "power","Background activity","battery saver|performance profile","backgroundActivity.profile",Choice(&[("balanced","Balanced"),("performance","Performance"),("battery-saver","Battery saver")]);
    "fetch","Git fetch interval","git polling","automaticGitFetchInterval",INTERVAL;
    "health","Provider refresh","provider health interval","providerHealthRefreshInterval",INTERVAL;
 }
 Environment {
    "server-name","Environment name","code server name","environmentName",Text;
    "code-mode","Code appearance","code dark mode|code light mode","defaultAppearance",Choice(&[("","Default"),("system","System"),("dark","Dark"),("light","Light")]);
    "environment-icon","Environment icon","server icon","environmentIcon",Choice(&[("null","Default"),("server","Server"),("cloud","Cloud"),("linux","Linux"),("desktop","Desktop"),("laptop","Laptop"),("mac-mini","Mac mini"),("mac-studio","Mac Studio")]);
 }
 Access {
    "runtime","Default runtime","approvals|permissions","defaultRuntimeMode",Status;
    "agent-browser","Agent browser access","browser permission","enableAgentBrowserAccess",Status;
    "tunnel","Preview tunnel","preview permission","enablePreviewTunnel",Status;
    "device","Device support","mobile device","enableDeviceSupport",Status;
    "agent-device","Agent device access","device permission","enableAgentDeviceAccess",Status;
    "sharing","Guest sharing","guest access","guestSharingEnabled",Status;
    "secrets","Secret providers","code secrets","secretProviders",Secret;
    "gateway","MCP gateway","agent mcp","mcpGatewayEnabled",Status;
 }
};
