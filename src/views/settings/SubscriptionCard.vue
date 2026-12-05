      <script setup lang="ts">
import { onMounted, ref } from "vue";
import { NCard, NButton, NSpace, NText, NTag, NIcon, NList, NListItem, NThing, NDropdown, NPopconfirm, NProgress, NInput, NModal, NSelect } from "naive-ui";
import { useMessage } from "@/composables/useNotify";
import { useSubscriptionStore, SUBSCRIPTION_PROVIDERS, type SubscriptionProvider } from "@/stores/subscription";
import { CardOutline, RefreshOutline, CheckmarkCircle, CubeOutline } from "@vicons/ionicons5";
const subscription = useSubscriptionStore();
const message = useMessage();
const tokenForm = ref({ provider: "openai" as SubscriptionProvider, access: "", accountId: "" });
const showTokenModal = ref(false);
const connectOptions = (provider: SubscriptionProvider) => [
  ...subscription.sources.filter((source) => source.provider === provider).map((source) => ({ label: `导入 ${source.source}`, key: `source:${source.path}` })),
  { label: "手动粘贴 Access Token", key: "manual" },
];
const handleConnectSelect = async (provider: SubscriptionProvider, key: string) => {
  if (key === "manual") { tokenForm.value = { provider, access: "", accountId: "" }; showTokenModal.value = true; return; }
  try { await subscription.connect(provider, key.slice("source:".length)); message.success("订阅已连接"); }
  catch (error) { message.error(`连接订阅失败：${error}`); }
};
const handleQueryQuota = async (provider: SubscriptionProvider) => { try { await subscription.queryQuota(provider); } catch (error) { message.error(`查询额度失败：${error}`); } };
const handleDisconnect = async (provider: SubscriptionProvider) => { try { await subscription.disconnect(provider); message.success("已断开订阅连接"); } catch (error) { message.error(`断开订阅失败：${error}`); } };
const saveToken = async () => { try { await subscription.saveToken(tokenForm.value.provider, tokenForm.value.access, tokenForm.value.accountId || undefined); showTokenModal.value = false; message.success("订阅已连接"); } catch (error) { message.error(`保存订阅凭证失败：${error}`); } };
const sourceKindName = (source?: string) => source === "cli" ? "官方 CLI" : source || "未知来源";
const formatExpires = (value?: number | null) => value ? new Date(value).toLocaleString() : "未知";
onMounted(async () => { try { await subscription.refreshStatuses(); await subscription.detectSources(); } catch (error) { console.error("读取订阅状态失败", error); } });
      </script>
      <template>
      <n-card
    class="settings-card"
    :bordered="false"
  >
      <template #header>
      <div class="card-header">
      <n-icon
    :size="20"
    depth="3"
  >
      <CardOutline />
      </n-icon>
      <span>订阅连接</span>
      <n-button
    quaternary
    size="small"
    :loading="subscription.isDetecting"
    @click="subscription.detectSources()"
  >
      <template #icon>
      <n-icon><RefreshOutline /></n-icon>
      </template>
    检测官方 CLI 凭证
      </n-button>
      </div>
      </template>

      <n-list hoverable>
      <n-list-item
    v-for="meta in SUBSCRIPTION_PROVIDERS"
    :key="meta.id"
  >
      <n-thing>
      <template #header>
      <n-space align="center">
      <span>{{ meta.name }}</span>
      <n-tag
    v-if="subscription.statuses[meta.id]?.connected"
    size="small"
    :bordered="false"
  >
    已连接
      </n-tag>
      <n-tag
    v-else
    size="small"
    :bordered="false"
    type="default"
  >
    未连接
      </n-tag>
      <n-tag
    v-if="subscription.statuses[meta.id]?.expired"
    size="small"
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
      <!-- 已连接：账号 / 来源 / 过期时间 -->
      <template v-if="subscription.statuses[meta.id]?.connected">
      <n-text depth="3">
      <n-icon
    :size="14"
    style="margin-right: 4px;"
  >
      <CheckmarkCircle />
      </n-icon>
    来源：{{ sourceKindName(subscription.statuses[meta.id]?.source ?? undefined) }}
      <template v-if="subscription.statuses[meta.id]?.accountId">
    ，账号：{{ subscription.statuses[meta.id]?.accountId }}
      </template>
      </n-text>
      <n-text depth="3">
      <n-icon
    :size="14"
    style="margin-right: 4px;"
  >
      <CubeOutline />
      </n-icon>
    过期时间：{{ formatExpires(subscription.statuses[meta.id]?.expires ?? undefined) }}
      <template v-if="subscription.statuses[meta.id]?.maskedAccess">
    ，Token：{{ subscription.statuses[meta.id]?.maskedAccess }}
      </template>
      </n-text>
      <!-- 额度窗口 -->
      <template v-if="subscription.quotas[meta.id]">
      <div
    v-for="w in subscription.quotas[meta.id]?.windows"
    :key="w.label"
    class="quota-window"
  >
      <div class="quota-window-head">
      <n-text
    depth="3"
    style="font-size: 12px;"
  >
    {{ w.label }}
      </n-text>
      <n-text
    depth="3"
    style="font-size: 12px;"
  >
      <template v-if="w.percent != null">已用 {{ w.percent }}%</template>
      <template v-if="w.resetsAt">，重置于 {{ w.resetsAt }}</template>
      </n-text>
      </div>
      <n-progress
    v-if="w.percent != null"
    type="line"
    :percentage="Math.min(100, Math.max(0, w.percent))"
    :color="'#000000'"
    :rail-color="'#F5F5F5'"
    :height="6"
    :show-indicator="false"
    style="margin-top: 2px;"
    />
      </div>
      </template>
      </template>
      <!-- 未连接：提示官方 CLI -->
      <n-text
    v-else
    depth="3"
  >
    使用 {{ meta.cliHint }} 登录后，点右上角「连接」导入订阅凭证；没有 CLI 也可手动粘贴 Access Token
      </n-text>
      </n-space>
      </template>

      <template #header-extra>
      <n-space>
      <!-- 连接下拉 -->
      <n-dropdown
    v-if="!subscription.statuses[meta.id]?.connected"
    trigger="click"
    :options="connectOptions(meta.id)"
    @select="(key: string) => handleConnectSelect(meta.id, key)"
  >
      <n-button
    size="small"
    type="primary"
  >
    连接
      </n-button>
      </n-dropdown>
      <!-- 已连接：查询额度 / 断开 -->
      <template v-else>
      <n-button
    size="small"
    :loading="subscription.quotaLoading[meta.id]"
    @click="handleQueryQuota(meta.id)"
  >
    查询额度
      </n-button>
      <n-popconfirm
    positive-text="断开"
    negative-text="取消"
    @positive-click="handleDisconnect(meta.id)"
  >
      <template #trigger>
      <n-button
    quaternary
    size="small"
  >
    断开
      </n-button>
      </template>
    确定断开 {{ meta.name }} 订阅连接？只删除本应用保存的凭证，不影响官方 CLI。
      </n-popconfirm>
      </template>
      </n-space>
      </template>
      </n-thing>
      </n-list-item>
      </n-list>

      <!-- 卡片底部提示 -->
      <template #footer>
      <n-text
    depth="3"
    style="font-size: 12px;"
  >
      <n-icon
    :size="12"
    style="margin-right: 4px;"
  >
      <CheckmarkCircle />
      </n-icon>
    订阅凭证复用官方 CLI 的 OAuth 登录，只读取不代刷新；凭证过期后运行对应官方 CLI 任意命令刷新，再重新导入。凭证存系统密钥链加密存储。
      </n-text>
      </template>
      </n-card>
      <n-modal v-model:show="showTokenModal" preset="dialog" title="手动连接订阅">
      <n-space vertical>
      <n-select v-model:value="tokenForm.provider" :options="SUBSCRIPTION_PROVIDERS.map(p => ({ label: p.name, value: p.id }))" />
      <n-input v-model:value="tokenForm.access" type="password" show-password-on="click" placeholder="Access Token" />
      <n-input v-model:value="tokenForm.accountId" placeholder="账号标识（可选）" />
      </n-space>
      <template #action><n-button type="primary" @click="saveToken">保存</n-button></template>
      </n-modal>
      </template>
      <style scoped lang="scss">
/* 设置主容器 */
.settings-view {
  height: 100%;
  background: $bg;
}

/* 设置内容区域 */
.settings-content {
  height: 100%;
}

/* 内容容器 - 限制最大宽度并居中
   宽屏/超宽屏下分级放宽，避免两侧大片留白（但设置项是一行行的表单/列表，
   放太宽反而拉散标签和操作按钮的视觉关联，所以放宽幅度比列表页克制） */
.settings-container {
  max-width: 700px;
  margin: 0 auto;
  padding: 5rem 2rem 8rem;

  @media (min-width: $bp-wide) {
    max-width: 900px;
  }

  @media (min-width: $bp-ultrawide) {
    max-width: 1000px;
  }
}

/* 页面标题区域 */
.page-header {
  margin-bottom: 4rem;
  display: flex;
  flex-direction: column;
  gap: 1rem;
}

.page-title {
  font-family: $font-serif;
  font-size: 2.5rem;
  font-weight: 700;
  line-height: $leading-display;
  color: $ink;
}

/* 订阅连接 - 额度窗口 */
.quota-window {
  max-width: 480px;

  .quota-window-head {
    display: flex;
    justify-content: space-between;
    align-items: baseline;
  }
}

/* 设置卡片样式 */
.settings-card {
  margin-bottom: 20px;
  background: $bg;
  border: $border-soft;
  transition:
    transform $duration $ease,
    box-shadow $duration $ease;

  &:hover {
    transform: translateY(-4px);
    box-shadow: $shadow-hover;
  }
}

/* 卡片标题样式 */
.card-header {
  display: flex;
  align-items: center;
  gap: 10px;
  font-size: 16px;
  font-weight: 600;

  .n-button {
    margin-left: auto;
  }
}

/* 通用设置分组标题 */
.settings-group-title {
  margin-top: 28px;
  margin-bottom: 12px;
  padding-bottom: 8px;
  border-bottom: 1px solid var(--color-line);
  font-size: 0.75rem;
  letter-spacing: 0.15em;
  color: $ink-soft;
}

.settings-group-title:first-child {
  margin-top: 0;
}

/* 危险/安全组：黑白单色下用加重分隔线 + 更深字色表达，不用彩色 */
.settings-group-title--danger {
  border-bottom-width: 2px;
  color: $ink;
}

/* 通用设置项 */
.general-setting-item {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 24px;
}

.general-setting-item + .general-setting-item {
  margin-top: 20px;
  padding-top: 20px;
  border-top: 1px solid var(--color-line-faint);
}

.general-setting-item--stack {
  flex-direction: column;
  align-items: stretch;
}

.general-setting-text {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.general-setting-label {
  font-weight: 600;
}

/* 检测最新版本弹窗 */
.version-check-body {
  display: flex;
  flex-direction: column;
  gap: 24px;
}

.version-check-current {
  font-size: 14px;
  color: $ink-soft;
}

.version-check-section {
  display: flex;
  flex-direction: column;
  gap: 12px;
  padding-top: 16px;
  border-top: $border-faint;
}

.version-check-section-header {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.version-check-section-label {
  font-weight: 600;
}

.version-check-link {
  margin-left: auto;
}

.version-check-progress {
  font-size: 12px;
  color: $ink-faint;
  font-family: $font-mono;
}

.version-check-notes {
  font-size: 13px;
  line-height: $leading-body;
  color: $ink-soft;
  max-height: 260px;
  overflow-y: auto;

  :deep(h1),
  :deep(h2),
  :deep(h3) {
    font-size: 14px;
    font-weight: 600;
    color: $ink;
    margin: 8px 0 4px;
  }

  :deep(ul),
  :deep(ol) {
    padding-left: 20px;
  }

  :deep(a) {
    color: $ink;
  }

  :deep(code) {
    font-family: $font-mono;
    background: $surface;
    padding: 1px 4px;
  }
}
      </style>
