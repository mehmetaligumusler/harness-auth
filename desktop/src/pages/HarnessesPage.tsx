import * as React from "react";
import { open } from "@tauri-apps/plugin-dialog";
import {
  Bot,
  CheckCircle2,
  Code2,
  Cpu,
  Download,
  FolderOpen,
  Pencil,
  Play,
  Plus,
  PowerOff,
  SlidersHorizontal,
  Sparkles,
  Terminal,
} from "lucide-react";
import {
  Badge,
  Button,
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
  Dialog,
  Input,
  Label,
  Select,
  Switch,
} from "@/components/ui";
import { PageHeader } from "@/components/common";
import { cn } from "@/lib/utils";
import { useApp, useT } from "@/stores/app";
import type {
  AccountKind,
  HarnessId,
  UnifiedAccountSummary,
} from "@/lib/types";

const KIND_LABEL: Record<AccountKind, string> = {
  claude_oauth: "Claude OAuth",
  custom_provider: "Özel Model / API",
  z_api: "Z.AI API",
  zcode_oauth: "ZCode OAuth",
  antigravity_oauth: "Antigravity",
  provider_api: "Sağlayıcı API",
};

const PROVIDER_DISPLAY: Record<string, string> = {
  anthropic: "Anthropic API",
  google: "Google Gemini API",
  openai: "OpenAI API",
  openrouter: "OpenRouter API",
  deepseek: "DeepSeek API",
  xai: "xAI (Grok) API",
  nvidia: "NVIDIA NIM API",
};

function modelsForAccount(acc: UnifiedAccountSummary | undefined): string[] {
  if (!acc) return [];
  if (acc.kind === "provider_api") {
    return acc.defaultModel ? [acc.defaultModel] : [];
  }
  if (acc.kind === "custom_provider") {
    const ids = acc.models.map((m) => m.id);
    if (acc.defaultModel && !ids.includes(acc.defaultModel)) ids.unshift(acc.defaultModel);
    return ids;
  }
  if (acc.kind === "zcode_oauth" || acc.kind === "z_api") {
    return Array.from(
      new Set([
        ...(acc.defaultModel ? [acc.defaultModel] : []),
        "glm-5.3",
        "glm-5.3-flash",
        "glm-5.2",
        "glm-5-turbo",
        "glm-4.7",
      ]),
    );
  }
  return [];
}

function slugForOpenCode(acc: UnifiedAccountSummary): string {
  if (acc.kind === "z_api") return "zai-api";
  if (acc.kind === "zcode_oauth") return "zcode-oauth";
  return acc.provider;
}

function openCodeGroupKey(acc: UnifiedAccountSummary): string {
  if (acc.kind === "z_api") return "z_api";
  if (acc.kind === "zcode_oauth") return "zcode_oauth";
  if (acc.kind === "provider_api") return `provider:${acc.provider}`;
  return `custom:${acc.id}`;
}

function HarnessQuickCard({
  harness,
  title,
  subtitle,
  icon,
  defaultAddKind,
  cliBadge,
  statusBadge,
  statusHint,
  compatibleAccounts,
  activeAccountId,
  activeModel,
  hideModelSelector,
  canLaunchFolder,
  extraAction,
}: {
  harness: HarnessId;
  title: string;
  subtitle: string;
  icon: React.ReactNode;
  defaultAddKind: AccountKind;
  cliBadge: React.ReactNode;
  statusBadge: React.ReactNode;
  statusHint?: string | null;
  compatibleAccounts: UnifiedAccountSummary[];
  activeAccountId: string | null;
  activeModel: string | null;
  hideModelSelector?: boolean;
  canLaunchFolder?: boolean;
  extraAction?: React.ReactNode;
}) {
  const t = useT();
  const state = useApp((s) => s.state)!;
  const openAddModalFor = useApp((s) => s.openAddModalFor);
  const openEditModalFor = useApp((s) => s.openEditModalFor);
  const activateForHarness = useApp((s) => s.activateForHarness);
  const launchHarness = useApp((s) => s.launchHarness);
  const busy = useApp(
    (s) => !!s.busy[`harness:${harness}`] || !!s.busy[`launch:${harness}`],
  );

  const pickAndLaunch = async () => {
    if (!canLaunchFolder) {
      await launchHarness(harness);
      return;
    }
    const defaultFolder =
      state.settings.claudeDefaultFolder ??
      state.settings.recentFolders[0] ??
      undefined;
    try {
      const picked = await open({
        directory: true,
        multiple: false,
        defaultPath: defaultFolder,
      });
      if (typeof picked === "string") {
        await launchHarness(harness, picked);
      }
    } catch {
      /* cancelled */
    }
  };

  return (
    <Card className="flex flex-col justify-between">
      <CardHeader className="pb-3">
        <div className="flex items-start justify-between gap-2">
          <div className="flex items-center gap-2.5">
            <div className="flex h-9 w-9 items-center justify-center rounded-lg bg-primary/10 text-primary">
              {icon}
            </div>
            <div>
              <CardTitle className="text-base">{title}</CardTitle>
              <CardDescription className="text-xs">{subtitle}</CardDescription>
            </div>
          </div>
          <div className="flex flex-wrap items-center justify-end gap-1.5">
            {cliBadge}
            {statusBadge}
          </div>
        </div>
        {statusHint && (
          <div className="mt-2 truncate rounded bg-muted/40 px-2.5 py-1 font-mono text-[11px] text-muted-foreground">
            {statusHint}
          </div>
        )}
      </CardHeader>

      <CardContent className="space-y-3">
        {compatibleAccounts.length === 0 ? (
          <div className="flex items-center justify-between rounded-md border border-dashed px-3 py-3 text-xs text-muted-foreground">
            <span>{t("noCompatibleAccounts")}</span>
            <Button
              size="sm"
              variant="outline"
              onClick={() => openAddModalFor(defaultAddKind)}
            >
              <Plus className="h-3.5 w-3.5" />
              {t("addAccountCta")}
            </Button>
          </div>
        ) : (
          <div className="max-h-64 space-y-1.5 overflow-y-auto pr-0.5">
            {compatibleAccounts.map((acc) => {
              const isActive = activeAccountId === acc.id;
              const models = hideModelSelector ? [] : modelsForAccount(acc);
              const currentModel =
                isActive && activeModel
                  ? activeModel
                  : acc.defaultModel ?? models[0] ?? undefined;
              const hint = acc.userHint || acc.keyHint || acc.baseUrl || acc.provider;

              return (
                <div
                  key={acc.id}
                  className={cn(
                    "flex flex-wrap items-center justify-between gap-2 rounded-md border px-2.5 py-2 transition-colors",
                    isActive
                      ? "border-primary/60 bg-primary/10"
                      : "border-border bg-background hover:bg-accent/50",
                  )}
                >
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => {
                      if (!isActive) {
                        void activateForHarness(harness, acc.id, currentModel);
                      }
                    }}
                    className="flex min-w-0 flex-1 items-center gap-2 text-left disabled:opacity-60"
                  >
                    <CheckCircle2
                      className={cn(
                        "h-4 w-4 shrink-0",
                        isActive ? "text-primary" : "text-muted-foreground/30",
                      )}
                    />
                    <div className="min-w-0 flex-1">
                      <div className="flex flex-wrap items-center gap-1.5">
                        <span className="truncate text-sm font-medium">{acc.name}</span>
                        <Badge variant="secondary" className="text-[10px]">
                          {KIND_LABEL[acc.kind]}
                        </Badge>
                      </div>
                      {hint && (
                        <div className="truncate font-mono text-[11px] text-muted-foreground">
                          {hint}
                        </div>
                      )}
                    </div>
                  </button>

                  <div className="flex shrink-0 items-center gap-1">
                    {!hideModelSelector && isActive && models.length > 1 && (
                      <Select
                        className="h-7 w-32 px-2 text-xs font-mono"
                        value={currentModel ?? ""}
                        disabled={busy}
                        onChange={(e) =>
                          void activateForHarness(harness, acc.id, e.target.value)
                        }
                      >
                        {models.map((m) => (
                          <option key={m} value={m}>
                            {m}
                          </option>
                        ))}
                      </Select>
                    )}

                    {isActive ? (
                      <Badge variant="success" className="text-[10px]">
                        {t("active")}
                      </Badge>
                    ) : (
                      <Button
                        size="sm"
                        variant="ghost"
                        className="h-7 px-2 text-xs"
                        disabled={busy}
                        onClick={() =>
                          void activateForHarness(harness, acc.id, currentModel)
                        }
                      >
                        Geçiş Yap
                      </Button>
                    )}

                    <Button
                      size="sm"
                      variant="ghost"
                      className="h-7 w-7 p-0"
                      onClick={() => openEditModalFor(acc.id)}
                      title={t("edit")}
                    >
                      <Pencil className="h-3.5 w-3.5" />
                    </Button>
                  </div>
                </div>
              );
            })}
          </div>
        )}

        <div className="flex flex-wrap items-center justify-between gap-2 border-t pt-2.5">
          <div className="flex flex-wrap items-center gap-1.5">
            <Button
              size="sm"
              variant="outline"
              disabled={busy}
              onClick={() => openAddModalFor(defaultAddKind)}
            >
              <Plus className="h-3.5 w-3.5" />
              {t("add")}
            </Button>
            {extraAction}
          </div>

          <Button
            size="sm"
            variant="secondary"
            disabled={busy}
            onClick={() => void pickAndLaunch()}
          >
            {canLaunchFolder ? (
              <FolderOpen className="h-3.5 w-3.5" />
            ) : (
              <Play className="h-3.5 w-3.5" />
            )}
            {canLaunchFolder ? t("launch") : t("zcodeLaunchApp")}
          </Button>
        </div>
      </CardContent>
    </Card>
  );
}

interface OpenCodeGroup {
  key: string;
  title: string;
  accounts: UnifiedAccountSummary[];
  isGroupActive: boolean;
  isCustomGroup?: boolean;
}

function OpenCodeGroupedCard({
  accounts,
}: {
  accounts: UnifiedAccountSummary[];
}) {
  const t = useT();
  const state = useApp((s) => s.state)!;
  const openAddModalFor = useApp((s) => s.openAddModalFor);
  const openEditModalFor = useApp((s) => s.openEditModalFor);
  const opencodeToggleAccount = useApp((s) => s.opencodeToggleAccount);
  const opencodeSetDefaultAccount = useApp((s) => s.opencodeSetDefaultAccount);
  const launchHarness = useApp((s) => s.launchHarness);
  const busy = useApp(
    (s) => !!s.busy["harness:opencode"] || !!s.busy["launch:opencode"],
  );

  const zApiAccounts = accounts.filter((a) => a.kind === "z_api");
  const zcodeAccounts = accounts.filter((a) => a.kind === "zcode_oauth");
  const customAccounts = accounts.filter((a) => a.kind === "custom_provider");

  const providerMap = new Map<string, UnifiedAccountSummary[]>();
  for (const acc of accounts) {
    if (acc.kind !== "provider_api") continue;
    const list = providerMap.get(acc.provider) ?? [];
    list.push(acc);
    providerMap.set(acc.provider, list);
  }

  const providers = state.opencodeLive.providers;
  const authHints = state.opencodeLive.authKeyHints ?? {};
  const groupActive = state.settings.opencodeGroupActive ?? {};

  const groups: OpenCodeGroup[] = [];
  if (zApiAccounts.length > 0) {
    const isOn = providers.some(
      (p) => p.id === "zai-api" || p.id.startsWith("zai-api-"),
    );
    groups.push({
      key: "z_api",
      title: "Z.AI API",
      accounts: zApiAccounts,
      isGroupActive: isOn,
    });
  }
  if (zcodeAccounts.length > 0) {
    const isOn = providers.some(
      (p) => p.id === "zcode-oauth" || p.id.startsWith("zcode-oauth-"),
    );
    groups.push({
      key: "zcode_oauth",
      title: "ZCode Proxy (OAuth)",
      accounts: zcodeAccounts,
      isGroupActive: isOn,
    });
  }
  for (const [prov, list] of providerMap.entries()) {
    groups.push({
      key: `provider:${prov}`,
      title: PROVIDER_DISPLAY[prov] ?? `${prov.toUpperCase()} API`,
      accounts: list,
      isGroupActive: !!authHints[prov],
    });
  }
  if (customAccounts.length > 0) {
    groups.push({
      key: "custom_provider",
      title: "Özel Modeller / API",
      accounts: customAccounts,
      isGroupActive: customAccounts.some((c) =>
        providers.some((p) => p.id === slugForOpenCode(c)),
      ),
      isCustomGroup: true,
    });
  }

  const resolveActiveInGroup = (group: OpenCodeGroup, acc: UnifiedAccountSummary): boolean => {
    if (group.isCustomGroup) {
      return providers.some((p) => p.id === slugForOpenCode(acc));
    }
    if (!group.isGroupActive) return false;
    const recorded = groupActive[openCodeGroupKey(acc)];
    if (recorded && group.accounts.some((a) => a.id === recorded)) {
      return recorded === acc.id;
    }
    if (acc.kind === "provider_api") {
      const hint = authHints[acc.provider];
      if (hint && acc.keyHint === hint) return true;
    }
    return group.accounts[0]?.id === acc.id;
  };

  const pickAndLaunch = async () => {
    const defaultFolder =
      state.settings.claudeDefaultFolder ??
      state.settings.recentFolders[0] ??
      undefined;
    try {
      const picked = await open({
        directory: true,
        multiple: false,
        defaultPath: defaultFolder,
      });
      if (typeof picked === "string") {
        await launchHarness("opencode", picked);
      }
    } catch {
      /* cancelled */
    }
  };

  return (
    <Card className="flex flex-col justify-between">
      <CardHeader className="pb-3">
        <div className="flex items-start justify-between gap-2">
          <div className="flex items-center gap-2.5">
            <div className="flex h-9 w-9 items-center justify-center rounded-lg bg-primary/10 text-primary">
              <Code2 className="h-5 w-5" />
            </div>
            <div>
              <CardTitle className="text-base">OpenCode</CardTitle>
              <CardDescription className="text-xs">
                Her sağlayıcı grubunda aktif hesabı seç; birden fazla grup aynı anda açık kalabilir
              </CardDescription>
            </div>
          </div>
          <div className="flex flex-wrap items-center justify-end gap-1.5">
            <Badge variant={state.opencodeLive.cli.found ? "success" : "secondary"}>
              {state.opencodeLive.cli.found
                ? `CLI ${state.opencodeLive.cli.version ?? "OK"}`
                : t("cliMissing")}
            </Badge>
            <Badge variant={providers.length === 0 ? "outline" : "success"}>
              {providers.length} sağlayıcı aktif
            </Badge>
          </div>
        </div>
        {(state.opencodeLive.activeModel ?? state.opencodeLive.configPath) && (
          <div className="mt-2 truncate rounded bg-muted/40 px-2.5 py-1 font-mono text-[11px] text-muted-foreground">
            {state.opencodeLive.activeModel ?? state.opencodeLive.configPath}
          </div>
        )}
      </CardHeader>

      <CardContent className="space-y-3">
        {groups.length === 0 ? (
          <div className="flex items-center justify-between rounded-md border border-dashed px-3 py-3 text-xs text-muted-foreground">
            <span>{t("noCompatibleAccounts")}</span>
            <Button
              size="sm"
              variant="outline"
              onClick={() => openAddModalFor("custom_provider")}
            >
              <Plus className="h-3.5 w-3.5" />
              {t("addAccountCta")}
            </Button>
          </div>
        ) : (
          <div className="max-h-72 space-y-3 overflow-y-auto pr-0.5">
            {groups.map((group) => (
              <div key={group.key} className="space-y-1.5 rounded-md border bg-muted/15 p-2">
                <div className="flex items-center justify-between gap-2 px-1">
                  <div className="flex items-center gap-1.5">
                    <span className="text-xs font-semibold">{group.title}</span>
                    {group.isGroupActive ? (
                      <Badge variant="success" className="text-[10px]">
                        Açık
                      </Badge>
                    ) : (
                      <Badge variant="outline" className="text-[10px]">
                        Kapalı
                      </Badge>
                    )}
                  </div>
                  {!group.isCustomGroup && group.isGroupActive && (
                    <Button
                      size="sm"
                      variant="ghost"
                      className="h-6 px-2 text-[11px] text-muted-foreground"
                      disabled={busy}
                      onClick={() => {
                        const activeAcc =
                          group.accounts.find((a) => resolveActiveInGroup(group, a)) ??
                          group.accounts[0];
                        if (activeAcc) {
                          void opencodeToggleAccount(activeAcc.id, false);
                        }
                      }}
                    >
                      <PowerOff className="mr-1 h-3 w-3" />
                      Kapat
                    </Button>
                  )}
                </div>

                <div className="space-y-1">
                  {group.accounts.map((acc) => {
                    const isActive = resolveActiveInGroup(group, acc);
                    const ocSlug = slugForOpenCode(acc);
                    const isDefault =
                      !!state.opencodeLive.activeModel &&
                      state.opencodeLive.activeModel.startsWith(`${ocSlug}/`) &&
                      isActive;
                    const models = modelsForAccount(acc);
                    const currentModel =
                      acc.defaultModel ?? models[0] ?? undefined;
                    const hint =
                      acc.userHint || acc.keyHint || acc.baseUrl || acc.provider;

                    return (
                      <div
                        key={acc.id}
                        className={cn(
                          "flex flex-wrap items-center justify-between gap-2 rounded border px-2 py-1.5 transition-colors",
                          isActive
                            ? "border-primary/60 bg-primary/10"
                            : "border-border/70 bg-background hover:bg-accent/50",
                        )}
                      >
                        {group.isCustomGroup ? (
                          <div className="flex min-w-0 flex-1 items-center gap-2">
                            <Switch
                              checked={isActive}
                              disabled={busy}
                              onCheckedChange={(checked) =>
                                void opencodeToggleAccount(acc.id, checked, currentModel)
                              }
                            />
                            <div className="min-w-0 flex-1">
                              <div className="truncate text-sm font-medium">{acc.name}</div>
                              {hint && (
                                <div className="truncate font-mono text-[11px] text-muted-foreground">
                                  {hint}
                                </div>
                              )}
                            </div>
                          </div>
                        ) : (
                          <button
                            type="button"
                            disabled={busy}
                            onClick={() => {
                              if (!isActive) {
                                void opencodeToggleAccount(acc.id, true, currentModel);
                              }
                            }}
                            className="flex min-w-0 flex-1 items-center gap-2 text-left disabled:opacity-60"
                          >
                            <CheckCircle2
                              className={cn(
                                "h-4 w-4 shrink-0",
                                isActive ? "text-primary" : "text-muted-foreground/30",
                              )}
                            />
                            <div className="min-w-0 flex-1">
                              <div className="truncate text-sm font-medium">{acc.name}</div>
                              {hint && (
                                <div className="truncate font-mono text-[11px] text-muted-foreground">
                                  {hint}
                                </div>
                              )}
                            </div>
                          </button>
                        )}

                        <div className="flex shrink-0 items-center gap-1">
                          {isDefault ? (
                            <Badge variant="success" className="text-[10px]">
                              Varsayılan
                            </Badge>
                          ) : isActive ? (
                            <Button
                              size="sm"
                              variant="ghost"
                              className="h-7 px-2 text-xs"
                              disabled={busy}
                              onClick={() =>
                                void opencodeSetDefaultAccount(acc.id, currentModel)
                              }
                            >
                              Varsayılan Yap
                            </Button>
                          ) : !group.isCustomGroup ? (
                            <Button
                              size="sm"
                              variant="ghost"
                              className="h-7 px-2 text-xs"
                              disabled={busy}
                              onClick={() =>
                                void opencodeToggleAccount(acc.id, true, currentModel)
                              }
                            >
                              Geçiş Yap
                            </Button>
                          ) : null}

                          <Button
                            size="sm"
                            variant="ghost"
                            className="h-7 w-7 p-0"
                            onClick={() => openEditModalFor(acc.id)}
                            title={t("edit")}
                          >
                            <Pencil className="h-3.5 w-3.5" />
                          </Button>
                        </div>
                      </div>
                    );
                  })}
                </div>
              </div>
            ))}
          </div>
        )}

        <div className="flex flex-wrap items-center justify-between gap-2 border-t pt-2.5">
          <Button
            size="sm"
            variant="outline"
            disabled={busy}
            onClick={() => openAddModalFor("custom_provider")}
          >
            <Plus className="h-3.5 w-3.5" />
            {t("add")}
          </Button>
          <Button
            size="sm"
            variant="secondary"
            disabled={busy}
            onClick={() => void pickAndLaunch()}
          >
            <FolderOpen className="h-3.5 w-3.5" />
            {t("launch")}
          </Button>
        </div>
      </CardContent>
    </Card>
  );
}

export function HarnessesPage() {
  const t = useT();
  const state = useApp((s) => s.state);
  const importSystemAccounts = useApp((s) => s.importSystemAccounts);
  const captureClaudeOAuth = useApp((s) => s.captureClaudeOAuth);
  const captureAgyOAuth = useApp((s) => s.captureAgyOAuth);
  const restartHermesGateway = useApp((s) => s.restartHermesGateway);
  const saveSettings = useApp((s) => s.saveSettings);
  const busy = useApp((s) => s.busy);

  const [claudeMapOpen, setClaudeMapOpen] = React.useState(false);
  const [haikuModel, setHaikuModel] = React.useState("glm-4.7");
  const [sonnetModel, setSonnetModel] = React.useState("glm-5-turbo");
  const [opusModel, setOpusModel] = React.useState("glm-5.2[1m]");
  const [compactWin, setCompactWin] = React.useState("1000000");

  React.useEffect(() => {
    if (state?.settings) {
      setHaikuModel(state.settings.claudeZHaikuModel || "glm-4.7");
      setSonnetModel(state.settings.claudeZSonnetModel || "glm-5-turbo");
      setOpusModel(state.settings.claudeZOpusModel || "glm-5.2[1m]");
      setCompactWin(state.settings.claudeAutoCompactWindow || "1000000");
    }
  }, [
    state?.settings?.claudeZHaikuModel,
    state?.settings?.claudeZSonnetModel,
    state?.settings?.claudeZOpusModel,
    state?.settings?.claudeAutoCompactWindow,
  ]);

  if (!state) {
    return <div className="py-24 text-center text-muted-foreground">{t("loading")}</div>;
  }

  const allAccounts = state.accounts;
  const compat = (h: HarnessId) =>
    allAccounts.filter((a) => a.supportedHarnesses.includes(h));

  const effectiveClaudeActiveId =
    state.settings.claudeActiveSessionId ??
    (state.claudeLive.detectedMode === "claude_oauth"
      ? compat("claude").find(
          (a) =>
            a.kind === "claude_oauth" &&
            (!state.claudeLive.liveAccountHint ||
              a.userHint === state.claudeLive.liveAccountHint),
        )?.id ??
        compat("claude").find((a) => a.kind === "claude_oauth")?.id ??
        null
      : null);

  const effectiveZcodeActiveId =
    state.settings.zcodeAppActiveAccountId ??
    (state.zcodeLive.zaiMode === "api-key" && state.zcodeLive.activePersonalName
      ? compat("zcode").find(
          (a) =>
            a.kind === "z_api" &&
            (a.name === state.zcodeLive.activePersonalName ||
              a.name.startsWith(state.zcodeLive.activePersonalName!)),
        )?.id ?? null
      : state.zcodeLive.v2Exists && state.zcodeLive.zaiMode === "oauth"
        ? compat("zcode").find((a) => a.kind === "zcode_oauth")?.id ?? null
        : null);

  const effectiveAgyActiveId =
    state.settings.antigravityActiveSessionId ??
    (state.antigravityLive.hasKeyringToken || state.antigravityLive.hasFileToken
      ? compat("antigravity").find(
          (a) =>
            a.kind === "antigravity_oauth" &&
            ((state.antigravityLive.activeEmail &&
              a.userHint === state.antigravityLive.activeEmail) ||
              (state.antigravityLive.tokenHint &&
                a.keyHint === state.antigravityLive.tokenHint)),
        )?.id ??
        compat("antigravity").find((a) => a.kind === "antigravity_oauth")?.id ??
        null
      : null);

  const effectiveHermesActiveId =
    state.settings.hermesActiveAccountId ??
    (state.hermesLive.activeMethod
      ? compat("hermes").find(
          (a) =>
            a.kind === state.hermesLive.activeMethod &&
            (!state.hermesLive.apiKeyMasked ||
              a.keyHint === state.hermesLive.apiKeyMasked),
        )?.id ??
        compat("hermes").find((a) => a.kind === state.hermesLive.activeMethod)
          ?.id ??
        null
      : null);

  const unimportedOpenCodeProviders = state.opencodeLive.providers.filter(
    (p) =>
      !p.isManaged &&
      !!p.baseUrl &&
      !state.accounts.some(
        (a) =>
          a.kind === "custom_provider" &&
          (a.provider === p.id || a.baseUrl === p.baseUrl),
      ),
  );

  const saveClaudeModelMapping = async () => {
    await saveSettings({
      ...state.settings,
      claudeZHaikuModel: haikuModel.trim() || "glm-4.7",
      claudeZSonnetModel: sonnetModel.trim() || "glm-5-turbo",
      claudeZOpusModel: opusModel.trim() || "glm-5.2[1m]",
      claudeAutoCompactWindow: compactWin.trim() || "1000000",
    });
    setClaudeMapOpen(false);
  };

  return (
    <>
      <PageHeader
        title={t("harnessesTitle")}
        subtitle={t("harnessesSubtitle")}
        actions={
          <Button
            size="sm"
            variant="outline"
            disabled={!!busy["import"]}
            onClick={() => void importSystemAccounts()}
          >
            <Download className="h-4 w-4" />
            {t("importSystem")}
          </Button>
        }
      />

      {unimportedOpenCodeProviders.length > 0 && (
        <div className="mb-4 flex flex-wrap items-center justify-between gap-2 rounded-lg border border-primary/40 bg-primary/5 px-4 py-2.5 text-xs">
          <span>
            Sistemdeki <code className="font-mono">opencode.jsonc</code> dosyasında kasaya eklenmemiş{" "}
            <strong>{unimportedOpenCodeProviders.length}</strong> model/sağlayıcı bulundu (
            {unimportedOpenCodeProviders.map((p) => p.name).join(", ")}).
          </span>
          <Button
            size="sm"
            variant="default"
            disabled={!!busy["import"]}
            onClick={() => void importSystemAccounts()}
          >
            <Download className="h-3.5 w-3.5" />
            Kasaya İçe Aktar
          </Button>
        </div>
      )}

      <div className="grid grid-cols-1 gap-4 lg:grid-cols-2">
        {/* Claude Code */}
        <HarnessQuickCard
          harness="claude"
          title="Claude Code"
          subtitle="Tek aktif yöntem — Claude OAuth, Z.AI API, ZCode Proxy & Özel Model"
          icon={<Terminal className="h-5 w-5" />}
          defaultAddKind="claude_oauth"
          hideModelSelector
          cliBadge={
            <Badge variant={state.claudeLive.cli.found ? "success" : "secondary"}>
              {state.claudeLive.cli.found
                ? `CLI ${state.claudeLive.cli.version ?? "OK"}`
                : t("cliMissing")}
            </Badge>
          }
          statusBadge={
            <Badge
              variant={
                state.claudeLive.detectedMode === "disabled" ? "outline" : "default"
              }
            >
              {state.claudeLive.detectedMode}
            </Badge>
          }
          statusHint={
            state.claudeLive.liveModel ??
            state.claudeLive.liveAccountHint ??
            state.claudeLive.liveBaseUrl
          }
          compatibleAccounts={compat("claude")}
          activeAccountId={effectiveClaudeActiveId}
          activeModel={state.settings.claudeActiveModel}
          canLaunchFolder
          extraAction={
            <>
              <Button
                size="sm"
                variant="ghost"
                onClick={() => setClaudeMapOpen(true)}
                title="Z.AI / Proxy model eşleştirmelerini düzenle"
              >
                <SlidersHorizontal className="h-3.5 w-3.5" />
                Model Eşleştirme
              </Button>
              {state.claudeLive.hasCredentialsFile && (
                <Button
                  size="sm"
                  variant="ghost"
                  disabled={!!busy["captureClaude"]}
                  onClick={() => void captureClaudeOAuth()}
                >
                  Oturumu Yakala
                </Button>
              )}
            </>
          }
        />

        {/* OpenCode (grouped by provider kind) */}
        <OpenCodeGroupedCard accounts={compat("opencode")} />

        {/* ZCode Desktop (no model selector) */}
        <HarnessQuickCard
          harness="zcode"
          title="ZCode Desktop"
          subtitle="~/.zcode/v2 — ZCode OAuth & Z.AI API Anahtarı geçişi"
          icon={<Cpu className="h-5 w-5" />}
          defaultAddKind="z_api"
          hideModelSelector
          cliBadge={
            <Badge variant={state.zcodeLive.installed ? "success" : "secondary"}>
              {state.zcodeLive.installed ? t("cliInstalled") : t("cliMissing")}
            </Badge>
          }
          statusBadge={
            <Badge
              variant={state.zcodeLive.zaiMode === "api-key" ? "default" : "success"}
            >
              {state.zcodeLive.zaiMode === "oauth"
                ? "OAuth (Canlı)"
                : state.zcodeLive.zaiMode === "api-key"
                  ? "API Key (Canlı)"
                  : state.zcodeLive.zaiMode}
            </Badge>
          }
          statusHint={
            state.zcodeLive.activePersonalName ?? state.zcodeLive.selectedKey
          }
          compatibleAccounts={compat("zcode")}
          activeAccountId={effectiveZcodeActiveId}
          activeModel={null}
        />

        {/* Antigravity CLI */}
        <HarnessQuickCard
          harness="antigravity"
          title="Antigravity CLI (agy)"
          subtitle="Google OAuth oturum değiştirici"
          icon={<Sparkles className="h-5 w-5" />}
          defaultAddKind="antigravity_oauth"
          hideModelSelector
          cliBadge={
            <Badge variant={state.antigravityLive.cli.found ? "success" : "secondary"}>
              {state.antigravityLive.cli.found ? t("cliInstalled") : t("cliMissing")}
            </Badge>
          }
          statusBadge={
            <Badge
              variant={
                state.antigravityLive.hasKeyringToken || state.antigravityLive.hasFileToken
                  ? state.antigravityLive.isExpired
                    ? "warning"
                    : "success"
                  : "outline"
              }
            >
              {state.antigravityLive.hasKeyringToken || state.antigravityLive.hasFileToken
                ? "Oturum Aktif"
                : t("disabled")}
            </Badge>
          }
          statusHint={
            state.antigravityLive.activeEmail ?? state.antigravityLive.tokenHint
          }
          compatibleAccounts={compat("antigravity")}
          activeAccountId={effectiveAgyActiveId}
          activeModel={null}
          canLaunchFolder
          extraAction={
            <Button
              size="sm"
              variant="ghost"
              disabled={!!busy["captureAgy"]}
              onClick={() => void captureAgyOAuth()}
            >
              {t("agyCaptureBtn")}
            </Button>
          }
        />

        {/* Hermes Agent */}
        <HarnessQuickCard
          harness="hermes"
          title="Hermes Agent"
          subtitle="config.yaml & .env — ZCode OAuth, Z.AI, Sağlayıcı API veya Özel Model"
          icon={<Bot className="h-5 w-5" />}
          defaultAddKind="provider_api"
          cliBadge={
            <Badge variant={state.hermesLive.cli.found ? "success" : "secondary"}>
              {state.hermesLive.cli.found ? t("cliInstalled") : t("cliMissing")}
            </Badge>
          }
          statusBadge={
            <Badge
              variant={
                state.hermesLive.activeMethod === "zcode_oauth" ||
                state.hermesLive.activeMethod === "claude_oauth"
                  ? "success"
                  : state.hermesLive.activeMethod
                    ? "default"
                    : "outline"
              }
            >
              {state.hermesLive.activeMethod === "z_api"
                ? "Z.AI API (Canlı)"
                : state.hermesLive.activeMethod === "zcode_oauth"
                  ? "ZCode Proxy (Canlı)"
                  : state.hermesLive.activeMethod === "provider_api"
                    ? "Sağlayıcı API (Canlı)"
                    : state.hermesLive.activeMethod === "custom_provider"
                      ? "Özel Model (Canlı)"
                      : state.hermesLive.activeMethod === "claude_oauth"
                        ? "Claude OAuth (Canlı)"
                        : t("disabled")}
            </Badge>
          }
          statusHint={
            [
              state.hermesLive.modelDefault
                ? `${state.hermesLive.modelProvider ?? "model"} · ${state.hermesLive.modelDefault}`
                : state.hermesLive.configPath,
              state.hermesLive.gatewayAutostartReady
                ? "Telegram Gateway (Otomatik)"
                : null,
            ]
              .filter(Boolean)
              .join(" · ")
          }
          compatibleAccounts={compat("hermes")}
          activeAccountId={effectiveHermesActiveId}
          activeModel={state.settings.hermesActiveModel}
          canLaunchFolder
          extraAction={
            <Button
              size="sm"
              variant="ghost"
              disabled={!!busy["restartHermesGateway"]}
              onClick={() => void restartHermesGateway()}
            >
              Gateway Yeniden Başlat
            </Button>
          }
        />
      </div>

      {/* Claude Code Z.AI / Proxy Model Eşleştirme Modal */}
      <Dialog
        open={claudeMapOpen}
        onClose={() => setClaudeMapOpen(false)}
        title="Claude Code Model Eşleştirme"
        description="Z.AI API veya ZCode Proxy seçildiğinde settings.json env bloğuna yazılacak model adları"
      >
        <div className="space-y-3">
          <div>
            <Label>ANTHROPIC_DEFAULT_HAIKU_MODEL</Label>
            <Input
              className="mt-1 font-mono"
              value={haikuModel}
              onChange={(e) => setHaikuModel(e.target.value)}
              placeholder="glm-4.7"
            />
          </div>
          <div>
            <Label>ANTHROPIC_DEFAULT_SONNET_MODEL</Label>
            <Input
              className="mt-1 font-mono"
              value={sonnetModel}
              onChange={(e) => setSonnetModel(e.target.value)}
              placeholder="glm-5-turbo"
            />
          </div>
          <div>
            <Label>ANTHROPIC_DEFAULT_OPUS_MODEL</Label>
            <Input
              className="mt-1 font-mono"
              value={opusModel}
              onChange={(e) => setOpusModel(e.target.value)}
              placeholder="glm-5.2[1m]"
            />
          </div>
          <div>
            <Label>CLAUDE_CODE_AUTO_COMPACT_WINDOW</Label>
            <Input
              className="mt-1 font-mono"
              value={compactWin}
              onChange={(e) => setCompactWin(e.target.value)}
              placeholder="1000000"
            />
          </div>
          <div className="flex justify-end gap-2 pt-2">
            <Button variant="ghost" onClick={() => setClaudeMapOpen(false)}>
              {t("cancel")}
            </Button>
            <Button onClick={() => void saveClaudeModelMapping()}>
              {t("save")}
            </Button>
          </div>
        </div>
      </Dialog>
    </>
  );
}
