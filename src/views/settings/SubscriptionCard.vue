<!-- This Source Code Form is subject to the terms of the Mozilla Public
   - License, v. 2.0. If a copy of the MPL was not distributed with this
   - file, You can obtain one at https://mozilla.org/MPL/2.0/. -->

<script setup lang="ts">
import { onMounted, ref } from "vue";
import {
  NButton,
  NCard,
  NDatePicker,
  NDropdown,
  NForm,
  NFormItem,
  NIcon,
  NInput,
  NList,
  NListItem,
  NModal,
  NPopconfirm,
  NSpace,
  NTag,
  NText,
  NThing,
} from "naive-ui";
import { CardOutline, RefreshOutline } from "@vicons/ionicons5";
import { useMessage } from "@/composables/useNotify";
import {
  SUBSCRIPTION_PROVIDERS,
  useSubscriptionStore,
  type SubscriptionProvider,
  type SubscriptionSourceInfo,
} from "@/stores/subscription";

const subscription = useSubscriptionStore();
const message = useMessage();
const showTokenModal = ref(false);
const savingToken = ref(false);
const tokenForm = ref({
  provider: "openai" as SubscriptionProvider,
  access: "",
  accountId: "",
  expiresMs: null as number | null,
});

const sourceKindNames: Record<string, string> = {
  codex: "Codex CLI",
  claude_code: "Claude Code",
  kimi_code: "Kimi Code CLI",
};

const sourceKindName = (source?: string | null): string =>
  (source && sourceKindNames[source]) || source || "未知来源";

const formatExpires = (timestamp?: number | null): string => {
  if (!timestamp) return "未提供";
  return new Intl.DateTimeFormat("zh-CN", {
    dateStyle: "medium",
    timeStyle: "short",
  }).format(new Date(timestamp));
};

const sourcesFor = (provider: SubscriptionProvider): SubscriptionSourceInfo[] =>
  subscription.sources.filter((source) => source.provider === provider);

const connectOptions = (provider: SubscriptionProvider) => [
  ...sourcesFor(provider).map((source) => ({
    label: `从 ${sourceKindName(source.source)} 导入`,
    key: `src:${source.path}`,
  })),
  { label: "手动粘贴 Access Token", key: "manual" },
];

const handleConnectSelect = async (provider: SubscriptionProvider, key: string) => {
  if (key === "manual") {
    tokenForm.value = { provider, access: "", accountId: "", expiresMs: null };
    showTokenModal.value = true;
    return;
  }
  if (!key.startsWith("src:")) return;
  try {
    await subscription.connect(provider, key.slice(4));
    message.success(`${SUBSCRIPTION_PROVIDERS.find((item) => item.id === provider)?.name} 订阅已连接`);
  } catch (error) {
    message.error(`连接订阅失败：${error}`);
  }
};

const handleSaveToken = async () => {
  const access = tokenForm.value.access.trim();
  if (!access) {
    message.warning("请填写 Access Token");
    return;
  }
  savingToken.value = true;
  try {
    await subscription.saveToken(
      tokenForm.value.provider,
      access,
      tokenForm.value.accountId.trim() || undefined,
      tokenForm.value.expiresMs ?? undefined,
    );
    showTokenModal.value = false;
    message.success("订阅已连接");
  } catch (error) {
    message.error(`保存订阅凭证失败：${error}`);
  } finally {
    savingToken.value = false;
  }
};

const handleQueryQuota = async (provider: SubscriptionProvider) => {
  try {
    await subscription.queryQuota(provider);
  } catch (error) {
    message.error(`查询订阅额度失败：${error}`);
  }
};

const handleDisconnect = async (provider: SubscriptionProvider) => {
  try {
    await subscription.disconnect(provider);
    message.success("已断开订阅连接");
  } catch (error) {
    message.error(`断开订阅失败：${error}`);
  }
};

const refreshSources = async () => {
  try {
    await subscription.detectSources();
  } catch (error) {
    message.error(`检测官方 CLI 凭证失败：${error}`);
  }
};

onMounted(async () => {
  try {
    await subscription.refreshStatuses();
  } catch (error) {
    message.warning(`读取订阅连接状态失败：${error}`);
  }
  await refreshSources();
});
</script>

<template>
  <n-card
    class="settings-card"
    :bordered="false"
  >
    <template #header>
      <div class="card-header">
        <n-icon :size="20"><CardOutline /></n-icon>
        <span>订阅连接</span>
        <n-button
          quaternary
          size="small"
          :loading="subscription.isDetecting"
          @click="refreshSources"
        >
          <template #icon><n-icon><RefreshOutline /></n-icon></template>
          检测官方 CLI 凭证
        </n-button>
      </div>
    </template>

    <n-list>
      <n-list-item
        v-for="provider in SUBSCRIPTION_PROVIDERS"
        :key="provider.id"
      >
        <n-thing>
          <template #header>
            <n-space align="center">
              <span>{{ provider.name }}</span>
              <n-tag :bordered="false">
                {{ subscription.statuses[provider.id]?.connected ? "已连接" : "未连接" }}
              </n-tag>
              <n-tag
                v-if="subscription.statuses[provider.id]?.expired"
                :bordered="false"
              >
                已过期
              </n-tag>
            </n-space>
          </template>

          <template #description>
            <n-space
              vertical
              size="small"
            >
              <template v-if="subscription.statuses[provider.id]?.connected">
                <n-text depth="3">
                  来源：{{ sourceKindName(subscription.statuses[provider.id]?.source) }}
                  <template v-if="subscription.statuses[provider.id]?.accountId">
                    ，账号：{{ subscription.statuses[provider.id]?.accountId }}
                  </template>
                </n-text>
                <n-text depth="3">
                  过期时间：{{ formatExpires(subscription.statuses[provider.id]?.expires) }}
                  <template v-if="subscription.statuses[provider.id]?.maskedAccess">
                    ，Token：{{ subscription.statuses[provider.id]?.maskedAccess }}
                  </template>
                </n-text>
                <div
                  v-for="window in subscription.quotas[provider.id]?.windows ?? []"
                  :key="window.label"
                  class="quota-window"
                >
                  <span>{{ window.label }}</span>
                  <span v-if="window.percent != null">{{ Math.round(window.percent) }}%</span>
                  <span v-if="window.resetsAt">重置：{{ window.resetsAt }}</span>
                </div>
                <n-text
                  v-if="subscription.quotas[provider.id]?.plan"
                  depth="3"
                >
                  套餐：{{ subscription.quotas[provider.id]?.plan }}
                </n-text>
              </template>
              <n-text
                v-else
                depth="3"
              >
                使用 {{ provider.cliHint }} 登录后导入凭证，也可以手动粘贴 Access Token。
              </n-text>
            </n-space>
          </template>

          <template #header-extra>
            <n-space>
              <n-dropdown
                v-if="!subscription.statuses[provider.id]?.connected"
                trigger="click"
                :options="connectOptions(provider.id)"
                @select="(key: string) => handleConnectSelect(provider.id, key)"
              >
                <n-button size="small">连接</n-button>
              </n-dropdown>
              <template v-else>
                <n-button
                  size="small"
                  :loading="subscription.quotaLoading[provider.id]"
                  @click="handleQueryQuota(provider.id)"
                >
                  查询额度
                </n-button>
                <n-popconfirm
                  positive-text="断开"
                  negative-text="取消"
                  @positive-click="handleDisconnect(provider.id)"
                >
                  <template #trigger>
                    <n-button size="small">断开</n-button>
                  </template>
                  确定断开 {{ provider.name }} 订阅连接？只删除本应用保存的凭证，不影响官方 CLI。
                </n-popconfirm>
              </template>
            </n-space>
          </template>
        </n-thing>
      </n-list-item>
    </n-list>

    <template #footer>
      <n-text depth="3">
        订阅凭证存储在系统密钥链中；本应用不会代替官方 CLI 刷新凭证。
      </n-text>
    </template>
  </n-card>

  <n-modal
    v-model:show="showTokenModal"
    preset="card"
    style="width: 480px"
    :mask-closable="false"
  >
    <template #header>
      连接 {{ SUBSCRIPTION_PROVIDERS.find((provider) => provider.id === tokenForm.provider)?.name }} 订阅
    </template>
    <n-form label-placement="top">
      <n-form-item
        label="Access Token"
        required
      >
        <n-input
          v-model:value="tokenForm.access"
          type="textarea"
          placeholder="请粘贴官方 CLI 提供的 Access Token"
          :autosize="{ minRows: 3, maxRows: 6 }"
        />
      </n-form-item>
      <n-form-item label="账号 ID（可选）">
        <n-input
          v-model:value="tokenForm.accountId"
          placeholder="请输入账号 ID；OpenAI 查询额度时需要"
        />
      </n-form-item>
      <n-form-item label="过期时间（可选）">
        <n-date-picker
          v-model:value="tokenForm.expiresMs"
          type="datetime"
          clearable
          placeholder="请选择凭证过期时间"
          style="width: 100%"
        />
      </n-form-item>
      <n-space justify="end">
        <n-button @click="showTokenModal = false">取消</n-button>
        <n-button
          type="primary"
          :loading="savingToken"
          @click="handleSaveToken"
        >
          保存并连接
        </n-button>
      </n-space>
    </n-form>
  </n-modal>
</template>

<style scoped lang="scss">
.quota-window {
  display: flex;
  flex-wrap: wrap;
  justify-content: space-between;
  gap: 0.5rem 1rem;
  max-width: 480px;
  padding: 0.35rem 0;
  border-bottom: $border-soft;
  color: $ink-soft;
}
</style>
