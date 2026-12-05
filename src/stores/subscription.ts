/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

import { ref } from "vue";
import { defineStore } from "pinia";
import { invoke } from "@tauri-apps/api/core";

/**
 * 订阅连接 Store - 管理 OpenAI / Anthropic / Kimi 的官方订阅凭证
 *
 * 功能说明:
 * - 检测并导入各家官方 CLI（codex / Claude Code / Kimi Code）的 OAuth 凭证
 * - 支持手动粘贴 access token
 * - 查询各家订阅额度（5 小时 / 7 天等窗口）
 *
 * 设计约定（与 Pi Coding Agent 的凭证层一致）:
 * - 凭证统一存系统密钥链，refresh token 只存不用，过期委托官方 CLI 刷新
 * - 本 store 不持久化任何敏感数据，状态一律从后端 keyring 读取
 */

export type SubscriptionProvider = "openai" | "anthropic" | "kimi";

export interface SubscriptionStatus {
  provider: SubscriptionProvider;
  name: string;
  connected: boolean;
  source?: string | null;
  accountId?: string | null;
  expires?: number | null;
  expired: boolean;
  maskedAccess?: string | null;
}

export interface SubscriptionSourceInfo {
  provider: SubscriptionProvider;
  source: string;
  path: string;
  accountId?: string | null;
  expires?: number | null;
}

export interface QuotaWindow {
  label: string;
  percent?: number | null;
  resetsAt?: string | null;
}

export interface SubscriptionQuota {
  provider: SubscriptionProvider;
  plan?: string | null;
  windows: QuotaWindow[];
}

export const SUBSCRIPTION_PROVIDERS: Array<{
  id: SubscriptionProvider;
  name: string;
  cliHint: string;
}> = [
  { id: "openai", name: "OpenAI", cliHint: "codex CLI（~/.codex/auth.json）" },
  { id: "anthropic", name: "Anthropic", cliHint: "Claude Code（~/.claude/.credentials.json）" },
  { id: "kimi", name: "Kimi", cliHint: "Kimi Code CLI（~/.kimi/config.toml）" },
];

export const useSubscriptionStore = defineStore("subscription", () => {
  /** 三家提供商的连接状态 */
  const statuses = ref<Record<SubscriptionProvider, SubscriptionStatus | null>>({
    openai: null,
    anthropic: null,
    kimi: null,
  });

  /** 检测到的可导入凭证来源 */
  const sources = ref<SubscriptionSourceInfo[]>([]);

  /** 各提供商的额度查询结果缓存 */
  const quotas = ref<Record<SubscriptionProvider, SubscriptionQuota | null>>({
    openai: null,
    anthropic: null,
    kimi: null,
  });

  /** 正在查询额度的提供商 */
  const quotaLoading = ref<Record<SubscriptionProvider, boolean>>({
    openai: false,
    anthropic: false,
    kimi: false,
  });

  const isDetecting = ref(false);

  /** 从后端 keyring 刷新三家连接状态 */
  async function refreshStatuses(): Promise<void> {
    const list = await invoke<SubscriptionStatus[]>("get_subscription_statuses");
    for (const status of list) {
      statuses.value[status.provider] = status;
    }
  }

  /** 扫描官方 CLI 凭证文件 */
  async function detectSources(): Promise<void> {
    isDetecting.value = true;
    try {
      sources.value = await invoke<SubscriptionSourceInfo[]>("detect_subscription_sources");
    } finally {
      isDetecting.value = false;
    }
  }

  /** 从指定来源文件导入凭证 */
  async function connect(provider: SubscriptionProvider, path: string): Promise<void> {
    const status = await invoke<SubscriptionStatus>("connect_subscription", { provider, path });
    statuses.value[provider] = status;
    // 导入成功后该来源不再可导入
    sources.value = sources.value.filter((s) => !(s.provider === provider && s.path === path));
  }

  /** 手动粘贴 token 保存 */
  async function saveToken(
    provider: SubscriptionProvider,
    access: string,
    accountId?: string,
    expiresMs?: number
  ): Promise<void> {
    const status = await invoke<SubscriptionStatus>("save_subscription_token", {
      provider,
      access,
      accountId: accountId || null,
      expiresMs: expiresMs ?? null,
    });
    statuses.value[provider] = status;
  }

  /** 断开连接（只删 keyring 条目，不影响来源 CLI 自己的凭证） */
  async function disconnect(provider: SubscriptionProvider): Promise<void> {
    await invoke("disconnect_subscription", { provider });
    statuses.value[provider] = null;
    quotas.value[provider] = null;
  }

  /** 查询某家订阅额度 */
  async function queryQuota(provider: SubscriptionProvider): Promise<SubscriptionQuota> {
    quotaLoading.value[provider] = true;
    try {
      const quota = await invoke<SubscriptionQuota>("query_subscription_quota", { provider });
      quotas.value[provider] = quota;
      return quota;
    } finally {
      quotaLoading.value[provider] = false;
    }
  }

  return {
    statuses,
    sources,
    quotas,
    quotaLoading,
    isDetecting,
    refreshStatuses,
    detectSources,
    connect,
    saveToken,
    disconnect,
    queryQuota,
  };
});
