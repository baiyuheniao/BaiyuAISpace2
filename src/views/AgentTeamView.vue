<!-- This Source Code Form is subject to the terms of the Mozilla Public
   - License, v. 2.0. If a copy of the MPL was not distributed with this
   - file, You can obtain one at https://mozilla.org/MPL/2.0/. -->

<!--
  AgentTeamView.vue - Agent Team Mode (Workspace) 视图

  功能说明:
  - 工作组的新建/选择/删除
  - Agent 列表 + 状态展示，手动添加/删除 Agent
  - 单个 Agent 的对话面板（复用 ChatMessage.vue）
  - 整个工作组的活动时间线（消息 + 操作日志合并展示）
  - Agent 提议创建子 Agent / 申请休眠 / 向用户提问 / 高危工具审批 四类待处理事项的确认卡片
-->

<script setup lang="ts">
import { ref, reactive, computed, nextTick, onActivated, onBeforeUnmount, onMounted, watch } from "vue";
import { useRouter } from "vue-router";
import { open } from "@tauri-apps/plugin-dialog";
import { invoke } from "@tauri-apps/api/core";
import {
  NButton, NIcon, NSpace, NSelect, NEmpty, NModal, NForm, NFormItem, NInput, NInputNumber,
  NRadioGroup, NRadio, NCheckboxGroup, NCheckbox, NCard, NGrid, NGi, NList, NListItem, NThing,
  NTag, NText, NTimeline, NTimelineItem, NPopconfirm, NSwitch, NTooltip,
} from "naive-ui";
import {
  Add, TrashOutline, EnterOutline, AlarmOutline, PencilOutline, MegaphoneOutline,
  PauseOutline, PlayOutline, RefreshOutline, DocumentTextOutline, ImageOutline,
} from "@vicons/ionicons5";

import { useMessage } from "@/composables/useNotify";
import ChatMessage from "@/components/ChatMessage.vue";
import TokenCount from "@/components/TokenCount.vue";
import { countMessageTokens } from "@/utils/tokenCount";
import {
  useWorkspaceStore, AGENT_GUIDELINES_MAIN, AGENT_GUIDELINES_SUB,
  type AgentProposalEvent, type AgentRole, type AgentStatus, type CreateAgentRequest,
  type UpdateAgentRequest, type WorkspaceAgent, type WorkspaceAgentTask, type WorkspaceLogEntry,
  type ToolApprovalEvent,
} from "@/stores/workspace";
import { useSettingsStore } from "@/stores/settings";
import { useMCPStore } from "@/stores/mcp";
import { useKnowledgeBaseStore } from "@/stores/knowledgeBase";
import { useSkillsStore } from "@/stores/skills";

const workspace = useWorkspaceStore();
const settings = useSettingsStore();
const mcp = useMCPStore();
const kb = useKnowledgeBaseStore();
const skills = useSkillsStore();
const router = useRouter();
const message = useMessage();

// ============ 工作组 ============

const showCreateWorkspaceModal = ref(false);
const wsForm = ref({ name: "", description: "", maxAgents: 5, workingDirectory: null as string | null });

const chooseWorkspaceDirectory = async () => {
  const directory = await open({ directory: true, multiple: false, title: "选择团队项目目录" });
  if (typeof directory === "string") wsForm.value.workingDirectory = directory;
};

const changeCurrentWorkspaceDirectory = async () => {
  const current = workspace.currentWorkspace;
  if (!current) return;
  const directory = await open({ directory: true, multiple: false, title: "选择团队项目目录" });
  if (typeof directory !== "string") return;
  try {
    await workspace.updateWorkspaceDirectory(current.id, directory);
    message.success("已更换团队项目目录");
  } catch (e) { message.error(`更换项目目录失败: ${e}`); }
};

const workspaceOptions = computed(() =>
  workspace.workspaces.map((w) => ({ label: w.name, value: w.id }))
);

const handleSelectWorkspace = async (id: string) => {
  selectedAgentId.value = null;
  try {
    await workspace.selectWorkspace(id);
  } catch (e) {
    message.error(`加载工作组失败: ${e}`);
  }
};

const handleCreateWorkspace = async () => {
  if (!wsForm.value.name.trim()) {
    message.error("请填写工作组名称");
    return;
  }
  try {
    const ws = await workspace.createWorkspace(wsForm.value.name.trim(), wsForm.value.description.trim(), wsForm.value.maxAgents, wsForm.value.workingDirectory);
    showCreateWorkspaceModal.value = false;
    wsForm.value = { name: "", description: "", maxAgents: 5, workingDirectory: null };
    await handleSelectWorkspace(ws.id);
  } catch (e) {
    message.error(`创建失败: ${e}`);
  }
};

const handleDeleteWorkspace = async () => {
  if (!workspace.currentWorkspaceId) return;
  try {
    await workspace.deleteWorkspace(workspace.currentWorkspaceId);
    message.success("已删除工作组");
  } catch (e) {
    message.error(`删除失败: ${e}`);
  }
};

// ============ Agent 列表 / 创建 / 删除 ============

const selectedAgentId = ref<string | null>(null);
const selectedAgent = computed(() => workspace.agents.find((a) => a.id === selectedAgentId.value) ?? null);

const showCreateAgentModal = ref(false);
// 系统提示词预填默认协作行为准则（防止 Agent 间无意义互相唤醒刷 API 调用），
// 用户可见、可改、可删。主管/子 Agent 的准则略有差异（休眠条目子 Agent 才有）。
const roleGuidelines: Record<AgentRole, string> = {
  main: AGENT_GUIDELINES_MAIN,
  sub: AGENT_GUIDELINES_SUB,
};
const emptyAgentForm = (): CreateAgentRequest => ({
  workspaceId: workspace.currentWorkspaceId ?? "",
  name: "",
  role: "sub",
  provider: "",
  model: "",
  baseUrl: "",
  apiConfigId: "",
  systemPrompt: AGENT_GUIDELINES_SUB,
  mcpServerIds: [],
  knowledgeBaseIds: [],
  activeSkillIds: [],
  ragTopK: 5,
  ragRetrievalMode: "hybrid",
  ragRerankerConfigId: null,
  ragRerankerBaseUrl: null,
  ragRerankerModel: null,
  ragRerankTopN: null,
  requireToolApproval: true,
  enableThinking: false,
  includeThinkingHistory: false,
  maxToolRounds: 20,
  historyLimit: 40,
  maxTokens: null,
  toolWhitelist: [],
  fileAccessMode: "read",
  isolationMode: "shared",
});
const agentForm = ref<CreateAgentRequest>(emptyAgentForm());

const retrievalModeOptions = [
  { label: "混合检索（推荐）", value: "hybrid" },
  { label: "纯向量检索", value: "vector" },
  { label: "纯关键词检索", value: "keyword" },
];

/** 把选中的 reranker 配置 id 解析为 baseUrl/model 一并存到 Agent 上——Rust 后端
 *  只存 id 用于取密钥，base_url/model 得跟主聊天一样由前端 settings store 解析后传过去。 */
const resolveReranker = (configId: string | null) => {
  if (!configId) return { ragRerankerConfigId: null, ragRerankerBaseUrl: null, ragRerankerModel: null };
  const cfg = settings.rerankerApiConfigs.find((c) => c.id === configId);
  return {
    ragRerankerConfigId: configId,
    ragRerankerBaseUrl: cfg?.baseUrl ?? null,
    ragRerankerModel: cfg?.model ?? null,
  };
};

// 切换角色时，如果提示词还是另一个角色的默认准则（用户没改过），跟着换成
// 当前角色的版本；用户已经自己写过内容就不动。
watch(
  () => agentForm.value.role,
  (role, prev) => {
    if (prev && agentForm.value.systemPrompt === roleGuidelines[prev]) {
      agentForm.value.systemPrompt = roleGuidelines[role];
    }
  }
);

const openCreateAgentModal = () => {
  agentForm.value = emptyAgentForm();
  showCreateAgentModal.value = true;
};

const handleCreateAgent = async () => {
  if (!agentForm.value.name.trim()) {
    message.error("请填写 Agent 名称");
    return;
  }
  if (!agentForm.value.apiConfigId) {
    message.error("请选择 API 配置");
    return;
  }
  const config = settings.apiConfigs.find((c) => c.id === agentForm.value.apiConfigId);
  if (!config) {
    message.error("找不到所选的 API 配置");
    return;
  }
  try {
    await workspace.createAgent({
      ...agentForm.value,
      fileAccessMode: agentForm.value.role === "main" ? "write" : agentForm.value.fileAccessMode,
      workspaceId: workspace.currentWorkspaceId ?? "",
      provider: config.provider,
      model: config.model,
      baseUrl: config.baseUrl,
      ...resolveReranker(agentForm.value.ragRerankerConfigId ?? null),
    });
    showCreateAgentModal.value = false;
    message.success("Agent 已创建");
  } catch (e) {
    message.error(`创建失败: ${e}`);
  }
};

// ============ 编辑 Agent ============

const showEditAgentModal = ref(false);
const editAgentForm = ref<UpdateAgentRequest | null>(null);

const openEditAgentModal = (agent: WorkspaceAgent) => {
  editAgentForm.value = {
    id: agent.id,
    name: agent.name,
    provider: agent.provider,
    model: agent.model,
    baseUrl: agent.baseUrl,
    apiConfigId: agent.apiConfigId,
    systemPrompt: agent.systemPrompt,
    mcpServerIds: [...agent.mcpServerIds],
    knowledgeBaseIds: [...agent.knowledgeBaseIds],
    activeSkillIds: [...agent.activeSkillIds],
    ragTopK: agent.ragTopK,
    ragRetrievalMode: agent.ragRetrievalMode,
    ragRerankerConfigId: agent.ragRerankerConfigId,
    ragRerankerBaseUrl: agent.ragRerankerBaseUrl,
    ragRerankerModel: agent.ragRerankerModel,
    ragRerankTopN: agent.ragRerankTopN,
    requireToolApproval: agent.requireToolApproval,
    enableThinking: agent.enableThinking,
    // 旧数据可能没有这个字段（迁移默认 0），兜底防 undefined
    includeThinkingHistory: agent.includeThinkingHistory ?? false,
    // 旧数据可能没有这些字段（迁移有默认值），兜底防 undefined
    maxToolRounds: agent.maxToolRounds ?? 20,
    historyLimit: agent.historyLimit ?? 40,
    maxTokens: agent.maxTokens ?? null,
    toolWhitelist: [...(agent.toolWhitelist ?? [])],
    fileAccessMode: agent.fileAccessMode ?? "read",
    isolationMode: agent.isolationMode ?? "shared",
  };
  showEditAgentModal.value = true;
};

const handleUpdateAgent = async () => {
  const form = editAgentForm.value;
  if (!form) return;
  if (!form.name.trim()) {
    message.error("请填写 Agent 名称");
    return;
  }
  if (!form.apiConfigId) {
    message.error("请选择 API 配置");
    return;
  }
  const config = settings.apiConfigs.find((c) => c.id === form.apiConfigId);
  if (!config) {
    message.error("找不到所选的 API 配置");
    return;
  }
  try {
    await workspace.updateAgent({
      ...form,
      provider: config.provider,
      model: config.model,
      baseUrl: config.baseUrl,
      ...resolveReranker(form.ragRerankerConfigId),
    });
    showEditAgentModal.value = false;
    message.success("Agent 已更新");
  } catch (e) {
    message.error(`更新失败: ${e}`);
  }
};

// ============ 广播消息 ============

const showBroadcastModal = ref(false);
const broadcastContent = ref("");

const handleBroadcastSend = async () => {
  const content = broadcastContent.value.trim();
  if (!content) return;
  try {
    await workspace.sendUserMessage("all", content);
    broadcastContent.value = "";
    showBroadcastModal.value = false;
    message.success("已广播给所有 Agent");
  } catch (e) {
    message.error(`发送失败: ${e}`);
  }
};

const handleDeleteAgent = async (agentId: string) => {
  try {
    await workspace.deleteAgent(agentId);
    if (selectedAgentId.value === agentId) selectedAgentId.value = null;
  } catch (e) {
    message.error(`删除失败: ${e}`);
  }
};

const handleApplyWorktree = async (agent: WorkspaceAgent) => {
  try {
    const status = await workspace.worktreeStatus(agent.id);
    if (status.clean) {
      message.info("该 Agent worktree 没有未提交修改");
      return;
    }
    await workspace.applyAgentWorktree(agent.id);
    message.success("已将 worktree 修改应用到团队项目目录");
  } catch (e) {
    message.error(`应用 worktree 修改失败: ${e}`);
  }
};

const handleDiscardWorktree = async (agent: WorkspaceAgent) => {
  try {
    await workspace.discardAgentWorktreeChanges(agent.id);
    message.success("已放弃 worktree 的未提交修改，私有目录仍保留");
  } catch (e) {
    message.error(`放弃修改失败: ${e}`);
  }
};

// ============ 暂停 / 恢复（紧急停止手段） ============

const handlePauseAgent = async (agentId: string) => {
  try {
    await workspace.pauseAgent(agentId);
    message.success("已暂停");
  } catch (e) {
    message.error(`暂停失败: ${e}`);
  }
};

const handleResumeAgent = async (agent: WorkspaceAgent) => {
  try {
    await workspace.resumeAgent(agent.id);
    message.success(agent.status === "error" ? "已重新尝试上次任务" : "已恢复运行");
  } catch (e) {
    message.error(`${agent.status === "error" ? "重试" : "恢复"}失败: ${e}`);
  }
};

// ============ 待处理事项：MCP 工具调用审批 ============

// 各审批卡片上"记住选择"勾选状态，key 为 approvalId
const rememberApprovalChoices = reactive<Record<string, boolean>>({});

const handleResolveToolApproval = async (t: ToolApprovalEvent, approved: boolean) => {
  try {
    await workspace.resolveToolApproval(t.approvalId, approved, {
      remember: rememberApprovalChoices[t.approvalId] ?? false,
      agentId: t.agentId,
      toolName: t.toolName,
    });
    delete rememberApprovalChoices[t.approvalId];
  } catch (e) {
    message.error(`处理失败: ${e}`);
  }
};

// ============ 选中 Agent 的结构化任务清单 ============

const agentTasks = ref<WorkspaceAgentTask[]>([]);
const loadAgentTasks = async () => {
  if (!selectedAgentId.value) {
    agentTasks.value = [];
    return;
  }
  try {
    agentTasks.value = await workspace.listAgentTasks(selectedAgentId.value);
  } catch (e) {
    message.error(`读取任务清单失败: ${e}`);
  }
};
watch(selectedAgentId, loadAgentTasks, { immediate: true });

const handleToggleTask = async (taskId: string, done: boolean) => {
  try {
    await workspace.setTaskDone(taskId, done);
    await loadAgentTasks();
  } catch (e) {
    message.error(`更新任务状态失败: ${e}`);
  }
};

// Agent 自己增删改任务清单时后端会发 tasks-updated 事件（store 里把它变成
// tasksVersion 递增）；命中当前正看着的 Agent 就自动重拉，不用手动点刷新。
watch(
  () => workspace.tasksVersion,
  () => {
    if (workspace.lastTaskUpdateAgentId === selectedAgentId.value) void loadAgentTasks();
  }
);

// ============ 选中 Agent 的工作备忘（scratchpad） ============

const showScratchpadModal = ref(false);
const scratchpadDraft = ref("");

const openScratchpadModal = async () => {
  if (!selectedAgentId.value) return;
  try {
    // 先重拉一次 Agent 列表，拿到 Agent 最近写入的备忘，而不是页面加载时的旧快照。
    await workspace.loadAgents();
  } catch {
    // 拉取失败就用现有快照，弹窗照常打开
  }
  scratchpadDraft.value = selectedAgent.value?.scratchpad ?? "";
  showScratchpadModal.value = true;
};

const handleSaveScratchpad = async () => {
  if (!selectedAgentId.value) return;
  try {
    await workspace.setScratchpad(selectedAgentId.value, scratchpadDraft.value);
    showScratchpadModal.value = false;
    message.success("备忘已保存");
  } catch (e) {
    message.error(`保存失败: ${e}`);
  }
};

const handleClearScratchpad = async () => {
  if (!selectedAgentId.value) return;
  try {
    await workspace.setScratchpad(selectedAgentId.value, "");
    scratchpadDraft.value = "";
    message.success("备忘已清空");
  } catch (e) {
    message.error(`清空失败: ${e}`);
  }
};

const statusMeta: Record<AgentStatus, { label: string; type: "default" | "success" | "warning" | "error" | "info" }> = {
  idle: { label: "空闲", type: "default" },
  running: { label: "运行中", type: "success" },
  waiting_approval: { label: "等待审批", type: "warning" },
  waiting_answer: { label: "等待回答", type: "warning" },
  sleeping: { label: "已休眠", type: "info" },
  meeting: { label: "会议中", type: "info" },
  paused: { label: "已暂停", type: "warning" },
  error: { label: "异常", type: "error" },
};

// ============ 单 Agent 对话面板 ============

const newMessageContent = ref("");

const agentMessages = computed(() => {
  if (!selectedAgentId.value) return [];
  const id = selectedAgentId.value;
  return workspace.messages
    .filter((m) => m.fromAgentId === id || m.toAgentId === id || m.toAgentId === "all")
    .map((m) => ({
      id: m.id,
      role: (m.fromAgentId === id ? "assistant" : "user") as "assistant" | "user",
      content: m.fromAgentId === id || m.fromAgentId === "user" ? m.content : `[来自 ${workspace.agentName(m.fromAgentId)}] ${m.content}`,
      timestamp: m.createdAt,
      images: m.images,
    }));
});

/** 当前工作组与所选 Agent 对话中，已经加载到前端的可见文本 Token。 */
const workspaceTokenCount = computed(() => countMessageTokens(workspace.messages));
const agentTokenCount = computed(() => countMessageTokens(agentMessages.value));

// 待发送的图片附件（base64；发送给支持视觉的模型，并随消息入库）
const attachedMsgImages = ref<{ name: string; data: string; mediaType: string }[]>([]);
const msgImageInputRef = ref<HTMLInputElement | null>(null);

const handleMsgImagesSelected = (event: Event) => {
  const files = (event.target as HTMLInputElement).files;
  if (!files) return;
  for (const file of Array.from(files)) {
    if (!file.type.startsWith("image/")) continue;
    const reader = new FileReader();
    reader.onload = (e) => {
      const dataUrl = e.target?.result as string;
      const commaIdx = dataUrl.indexOf(",");
      if (commaIdx === -1) return;
      attachedMsgImages.value.push({
        name: file.name,
        data: dataUrl.slice(commaIdx + 1),
        mediaType: dataUrl.slice(5, dataUrl.indexOf(";")) || file.type,
      });
    };
    reader.readAsDataURL(file);
  }
  (event.target as HTMLInputElement).value = "";
};

const handleSendMessage = async () => {
  const content = newMessageContent.value.trim();
  if (!selectedAgentId.value || (!content && attachedMsgImages.value.length === 0)) return;
  try {
    await workspace.sendUserMessage(
      selectedAgentId.value,
      content,
      attachedMsgImages.value.length > 0
        ? attachedMsgImages.value.map((i) => ({ data: i.data, mediaType: i.mediaType }))
        : undefined
    );
    newMessageContent.value = "";
    attachedMsgImages.value = [];
  } catch (e) {
    message.error(`发送失败: ${e}`);
  }
};

// Enter 发送、Shift+Enter 换行。必须用 keydown 且判 isComposing：中文输入法
// 里敲回车是在确认候选字，keyup.enter 分不清这两种回车，字没打完消息就飞出
// 去了（keyCode 229 是老 WebView 里输入法组合键的兜底判据）。
const handleMessageKeydown = (e: KeyboardEvent) => {
  if (e.shiftKey || e.isComposing || e.keyCode === 229) return;
  e.preventDefault();
  void handleSendMessage();
};

// ============ 消息 / 时间线自动滚动 ============

// 新内容默认跟随滚动到底部；用户主动向上翻阅（离底部超过 40px）时暂停跟随，
// 翻回底部后恢复——别在用户看历史时把视口拽走。
const messageScrollRef = ref<HTMLElement | null>(null);
const timelineScrollRef = ref<HTMLElement | null>(null);
const messageStick = ref(true);
const timelineStick = ref(true);

const nearBottom = (el: HTMLElement) => el.scrollTop + el.clientHeight >= el.scrollHeight - 40;
const handleMessageScroll = () => {
  if (messageScrollRef.value) messageStick.value = nearBottom(messageScrollRef.value);
};
const handleTimelineScroll = () => {
  if (timelineScrollRef.value) timelineStick.value = nearBottom(timelineScrollRef.value);
};
const scrollToBottom = async (el: { value: HTMLElement | null }) => {
  await nextTick();
  if (el.value) el.value.scrollTop = el.value.scrollHeight;
};

watch(
  () => agentMessages.value.length,
  () => {
    if (messageStick.value) void scrollToBottom(messageScrollRef);
  }
);
watch(selectedAgentId, () => {
  messageStick.value = true;
  void scrollToBottom(messageScrollRef);
});

// ============ 活动时间线（消息 + 日志合并） ============

const logKindLabels: Record<string, string> = {
  agent_created: "创建 Agent",
  tool_call: "调用工具",
  agent_proposal: "提议创建 Agent",
  sleep_request: "申请休眠",
  question: "提问",
  acceptance_review: "验收唤醒",
  scheduled_trigger: "⏰ 定时触发",
  meeting: "会议",
  agent_note: "Agent 备注",
  error: "错误",
  auto_paused: "自动暂停",
  paused: "手动暂停",
  resumed: "恢复运行",
  auto_resumed: "自动恢复",
  tool_approval: "工具调用审批",
  pending_expired: "待处理事项过期",
};

const logTimelineType = (kind: string): "default" | "success" | "warning" | "error" | "info" => {
  if (kind === "error") return "error";
  if (kind === "agent_created" || kind === "resumed" || kind === "auto_resumed") return "success";
  if (kind === "sleep_request" || kind === "agent_proposal" || kind === "auto_paused" || kind === "paused" || kind === "tool_approval") return "warning";
  if (kind === "scheduled_trigger") return "info";
  return "info";
};

const logTitle = (l: WorkspaceLogEntry) => {
  const agent = l.agentId ? workspace.agentName(l.agentId) : "";
  return `${agent ? agent + " · " : ""}${logKindLabels[l.kind] ?? l.kind}`;
};

// 时间线过滤：工具调用/系统事件一多，真正的对话会被刷得看不见。
type TimelineCategory = "message" | "tool" | "system" | "error";
const timelineFilter = ref<"all" | TimelineCategory>("all");
const timelineFilterOptions = [
  { label: "全部", value: "all" },
  { label: "仅消息", value: "message" },
  { label: "工具调用", value: "tool" },
  { label: "系统事件", value: "system" },
  { label: "错误", value: "error" },
];
const logCategory = (kind: string): TimelineCategory => {
  if (kind === "error" || kind === "auto_paused") return "error";
  if (kind === "tool_call" || kind === "tool_approval") return "tool";
  return "system";
};

/** tool_call 日志带着完整 JSON 参数、Agent 间消息也可能很长，原样放进时间线
 *  会刷屏；截断展示，完整内容仍在对应的对话面板/应用日志/数据库里能看到。 */
const clipContent = (s: string, max = 160) => (s.length > max ? `${s.slice(0, max)} …` : s);

const timeline = computed(() => {
  const fromMessages =
    timelineFilter.value === "all" || timelineFilter.value === "message"
      ? workspace.messages.map((m) => ({
          id: `msg-${m.id}`,
          createdAt: m.createdAt,
          type: "success" as const,
          title: `${workspace.agentName(m.fromAgentId)} → ${workspace.agentName(m.toAgentId)}`,
          content: clipContent(m.content, 200),
        }))
      : [];
  const fromLogs = workspace.logs
    .filter((l) => timelineFilter.value === "all" || logCategory(l.kind) === timelineFilter.value)
    .map((l) => ({
      id: `log-${l.id}`,
      createdAt: l.createdAt,
      type: logTimelineType(l.kind),
      title: logTitle(l),
      content: l.kind === "tool_call" ? clipContent(l.content) : l.content,
    }));
  return [...fromMessages, ...fromLogs].sort((a, b) => a.createdAt - b.createdAt);
});

watch(
  () => timeline.value.length,
  () => {
    if (timelineStick.value) void scrollToBottom(timelineScrollRef);
  }
);

// 跨天的记录只显示时分秒会分不清是哪天的——非当天的补上"月/日"。
const formatTime = (ts: number) => {
  const d = new Date(ts);
  const now = new Date();
  const sameDay = d.getFullYear() === now.getFullYear() && d.getMonth() === now.getMonth() && d.getDate() === now.getDate();
  return sameDay ? d.toLocaleTimeString() : `${d.getMonth() + 1}/${d.getDate()} ${d.toLocaleTimeString()}`;
};

// ============ 待处理卡片的超时倒计时 ============

// 后端所有待人工处理的等待都是 10 分钟超时（PROPOSAL_TIMEOUT_SECS）。
const PENDING_TIMEOUT_MS = 10 * 60 * 1000;
const nowTick = ref(Date.now());
let nowTimer: number | undefined;

const pendingCountdown = (createdAt: number) => {
  const remain = createdAt + PENDING_TIMEOUT_MS - nowTick.value;
  if (remain <= 0) return "已超时，即将自动收场";
  const minutes = Math.ceil(remain / 60000);
  return `约 ${minutes} 分钟后超时`;
};

// ============ 定时任务（跳转到独立页面） ============

const openSchedulerPage = () => {
  const wid = workspace.currentWorkspace?.id;
  router.push({ name: "Scheduler", query: wid ? { workspace: wid } : {} });
};

// ============ 待处理事项：主 Agent 创建子 Agent 提议 ============

const proposalEdits = reactive<Record<string, CreateAgentRequest>>({});
watch(
  () => workspace.proposals,
  (list) => {
    for (const p of list) {
      if (!proposalEdits[p.proposalId]) {
        // 主 Agent 起草的职责说明后面附加默认协作行为准则（新 Agent 都是子
        // Agent），和手动创建路径保持一致；用户在卡片里仍然可改可删。
        proposalEdits[p.proposalId] = {
          ...p.draft,
          systemPrompt: p.draft.systemPrompt
            ? `${p.draft.systemPrompt}\n\n${AGENT_GUIDELINES_SUB}`
            : AGENT_GUIDELINES_SUB,
        };
      }
    }
  },
  { immediate: true, deep: true }
);

const handleApproveProposal = async (p: AgentProposalEvent) => {
  const edit = proposalEdits[p.proposalId];
  if (!edit.apiConfigId) {
    message.error("请先为这个新 Agent 选择 API 配置");
    return;
  }
  const config = settings.apiConfigs.find((c) => c.id === edit.apiConfigId);
  if (!config) {
    message.error("找不到所选的 API 配置");
    return;
  }
  try {
    await workspace.resolveProposal(p.proposalId, true, {
      ...edit,
      provider: config.provider,
      model: config.model,
      baseUrl: config.baseUrl,
    });
    delete proposalEdits[p.proposalId];
    message.success("已批准创建");
  } catch (e) {
    message.error(`处理失败: ${e}`);
  }
};

const handleRejectProposal = async (p: AgentProposalEvent) => {
  try {
    await workspace.resolveProposal(p.proposalId, false);
    delete proposalEdits[p.proposalId];
  } catch (e) {
    message.error(`处理失败: ${e}`);
  }
};

// ============ 待处理事项：休眠审批 / 提问 ============

const handleResolveSleep = async (requestId: string, approved: boolean) => {
  try {
    await workspace.resolveSleepRequest(requestId, approved);
  } catch (e) {
    message.error(`处理失败: ${e}`);
  }
};

const handleResolveRounds = async (requestId: string, approved: boolean) => {
  try {
    await workspace.resolveRoundsRequest(requestId, approved);
  } catch (e) {
    message.error(`处理失败: ${e}`);
  }
};

const answerDrafts = ref<Record<string, string>>({});
const handleAnswer = async (questionId: string) => {
  const answer = answerDrafts.value[questionId]?.trim();
  if (!answer) {
    message.warning("请输入回答");
    return;
  }
  try {
    await workspace.resolveQuestion(questionId, answer);
    delete answerDrafts.value[questionId];
  } catch (e) {
    message.error(`提交失败: ${e}`);
  }
};

// 同 handleMessageKeydown：Enter 提交、Shift+Enter 换行、输入法确认候选不误提交。
const handleAnswerKeydown = (questionId: string, e: KeyboardEvent) => {
  if (e.shiftKey || e.isComposing || e.keyCode === 229) return;
  e.preventDefault();
  void handleAnswer(questionId);
};

// ============ 初始化 ============

const restoreWorkspaceList = async () => {
  // 事件监听正常情况下已由 Layout 在应用启动时全局注册（这样 Agent 在别的
  // 页面提问/申请审批时也有徽标和左下角提醒）；这里再调用一次只是幂等兜底。
  // 事件监听失败或延迟不应阻塞工作组列表，目录选择和恢复必须先可用。
  // 这里直接拉取并写回 store：避免事件监听初始化的异步状态影响首屏的工作组选择器。
  // listWorkspaces 仍保留给其他调用方使用。
  try {
    const initialWorkspaces = await invoke<typeof workspace.workspaces>("workspace_list");
    workspace.workspaces = initialWorkspaces;
  } catch (e) {
    message.error(`加载工作组列表失败: ${e}`);
    return;
  }
  void workspace.initListeners();

  // 恢复上次选中的工作组（currentWorkspaceId 已持久化），把它的数据拉回来；
  // 工作组可能已在别处被删除，找不到就清空选择。
  const savedId = workspace.currentWorkspaceId;
  if (savedId) {
    if (workspace.workspaces.some((w) => w.id === savedId)) {
      await workspace.selectWorkspace(savedId);
    } else {
      workspace.currentWorkspaceId = null;
    }
  }

  nowTimer = window.setInterval(() => {
    nowTick.value = Date.now();
  }, 15000);

  await Promise.all([mcp.loadServers(), kb.loadKnowledgeBases(), skills.loadSkills()]);
};

onMounted(() => { void restoreWorkspaceList(); });
// 路由使用 keep-alive：回到本页也重新拉取，避免后台创建的工作组不显示。
onActivated(() => { void restoreWorkspaceList(); });

onBeforeUnmount(() => {
  if (nowTimer !== undefined) window.clearInterval(nowTimer);
});
</script>

<template>
  <div class="agent-team-view">
    <div class="page-header enter-up">
      <div class="header-left">
        <span class="eyebrow">Agents</span>
        <h1 class="page-title">
          协作团队
        </h1>
      </div>
      <div v-if="workspace.currentWorkspace" class="workspace-directory-summary">
        团队项目：{{ workspace.currentWorkspace.workingDirectory || "尚未选择" }}
        <n-button size="tiny" quaternary @click="changeCurrentWorkspaceDirectory">更换</n-button>
      </div>
      <n-space align="center">
        <TokenCount
          v-if="workspace.currentWorkspace"
          :label="workspace.hasMoreMessages ? '已载入工作组' : '当前工作组'"
          :count="workspaceTokenCount"
          :description="workspace.hasMoreMessages
            ? '估算值，仅统计已经加载的工作组消息；点击加载更早消息后会继续累加'
            : '估算值，仅统计工作组消息的可见文本；不含图片、系统提示词和工具上下文'"
          class="workspace-token-count"
        />
        <n-select
          :value="workspace.currentWorkspaceId"
          :options="workspaceOptions"
          placeholder="选择工作组"
          style="width: 220px"
          @update:value="handleSelectWorkspace"
        />
        <n-button
          type="primary"
          @click="showCreateWorkspaceModal = true"
        >
          <template #icon>
            <n-icon><Add /></n-icon>
          </template>
          新建工作组
        </n-button>
        <n-popconfirm
          v-if="workspace.currentWorkspace"
          positive-text="删除"
          negative-text="取消"
          @positive-click="handleDeleteWorkspace"
        >
          <template #trigger>
            <n-button
              type="error"
              ghost
            >
              <template #icon>
                <n-icon><TrashOutline /></n-icon>
              </template>
              删除当前工作组
            </n-button>
          </template>
          确定删除工作组「{{ workspace.currentWorkspace?.name }}」？里面所有 Agent 和消息记录都会被删除。
        </n-popconfirm>
      </n-space>
    </div>

    <n-empty
      v-if="!workspace.currentWorkspaceId"
      description="选择或新建一个工作组开始"
      style="margin-top: 120px"
    />

    <template v-else>
      <div
        v-if="workspace.proposals.length || workspace.sleepRequests.length || workspace.roundsRequests.length || workspace.questions.length || workspace.toolApprovals.length"
        class="pending-section"
      >
        <n-card
          v-for="p in workspace.proposals"
          :key="p.proposalId"
          class="pending-card"
          :title="`${p.proposedByAgentName} 提议创建新 Agent`"
        >
          <p class="pending-countdown">
            {{ pendingCountdown(p.createdAt) }}
          </p>
          <n-form
            label-placement="left"
            label-width="80px"
            size="small"
          >
            <n-form-item label="名称">
              <n-input
                v-model:value="proposalEdits[p.proposalId].name"
                placeholder="给这个 Agent 起个名字"
              />
            </n-form-item>
            <n-form-item label="职责说明">
              <n-input
                v-model:value="proposalEdits[p.proposalId].systemPrompt"
                type="textarea"
                :rows="2"
                placeholder="这个 Agent 的职责说明..."
              />
            </n-form-item>
            <n-form-item label="提议的模型">
              <n-text depth="3">
                {{ p.draft.provider }} / {{ p.draft.model }}（仅供参考，实际以下方选择的 API 配置为准）
              </n-text>
            </n-form-item>
            <n-form-item
              label="API 配置"
              required
            >
              <n-select
                v-model:value="proposalEdits[p.proposalId].apiConfigId"
                :options="settings.apiConfigOptions"
                placeholder="选择要使用的 API 配置"
              />
            </n-form-item>
            <n-form-item
              v-if="mcp.servers.length > 0"
              label="MCP 工具"
            >
              <n-checkbox-group v-model:value="proposalEdits[p.proposalId].mcpServerIds">
                <n-space
                  vertical
                  size="small"
                >
                  <n-checkbox
                    v-for="s in mcp.servers"
                    :key="s.id"
                    :value="s.id"
                    :label="s.name"
                  />
                </n-space>
              </n-checkbox-group>
            </n-form-item>
            <n-form-item
              v-if="kb.knowledgeBases.length > 0"
              label="知识库"
            >
              <n-checkbox-group v-model:value="proposalEdits[p.proposalId].knowledgeBaseIds">
                <n-space
                  vertical
                  size="small"
                >
                  <n-checkbox
                    v-for="item in kb.knowledgeBases"
                    :key="item.id"
                    :value="item.id"
                    :label="item.name"
                  />
                </n-space>
              </n-checkbox-group>
            </n-form-item>
            <n-form-item
              v-if="skills.skills.length > 0"
              label="Skill"
            >
              <n-checkbox-group v-model:value="proposalEdits[p.proposalId].activeSkillIds">
                <n-space
                  vertical
                  size="small"
                >
                  <n-checkbox
                    v-for="sk in skills.skills"
                    :key="sk.id"
                    :value="sk.id"
                    :label="sk.name"
                  />
                </n-space>
              </n-checkbox-group>
            </n-form-item>
          </n-form>
          <n-space justify="end">
            <n-button @click="handleRejectProposal(p)">
              拒绝
            </n-button>
            <n-button
              type="primary"
              @click="handleApproveProposal(p)"
            >
              批准并创建
            </n-button>
          </n-space>
        </n-card>

        <n-card
          v-for="r in workspace.sleepRequests"
          :key="r.requestId"
          class="pending-card"
          :title="`${r.agentName} 申请休眠`"
        >
          <p class="pending-countdown">
            {{ pendingCountdown(r.createdAt) }}
          </p>
          <p>原因：{{ r.reason || "未说明" }}</p>
          <n-space justify="end">
            <n-button @click="handleResolveSleep(r.requestId, false)">
              拒绝
            </n-button>
            <n-button
              type="primary"
              @click="handleResolveSleep(r.requestId, true)"
            >
              批准休眠
            </n-button>
          </n-space>
        </n-card>

        <n-card
          v-for="rr in workspace.roundsRequests"
          :key="rr.requestId"
          class="pending-card"
          :title="`${rr.agentName} 申请追加 ${rr.rounds} 轮工具调用`"
        >
          <p class="pending-countdown">
            {{ pendingCountdown(rr.createdAt) }}
          </p>
          <p>理由：{{ rr.reason || "未说明" }}（仅对该 Agent 本次唤醒有效，主 Agent 也可代为审批）</p>
          <n-space justify="end">
            <n-button @click="handleResolveRounds(rr.requestId, false)">
              拒绝
            </n-button>
            <n-button
              type="primary"
              @click="handleResolveRounds(rr.requestId, true)"
            >
              批准追加
            </n-button>
          </n-space>
        </n-card>

        <n-card
          v-for="q in workspace.questions"
          :key="q.questionId"
          class="pending-card"
          :title="`${q.agentName} 的提问`"
        >
          <p class="pending-countdown">
            {{ pendingCountdown(q.createdAt) }}
          </p>
          <p>{{ q.question }}</p>
          <div class="answer-row">
            <n-input
              v-model:value="answerDrafts[q.questionId]"
              type="textarea"
              :autosize="{ minRows: 1, maxRows: 4 }"
              placeholder="输入回答，Enter 提交、Shift+Enter 换行..."
              @keydown.enter="handleAnswerKeydown(q.questionId, $event)"
            />
            <n-button
              type="primary"
              @click="handleAnswer(q.questionId)"
            >
              提交回答
            </n-button>
          </div>
        </n-card>

        <n-card
          v-for="t in workspace.toolApprovals"
          :key="t.approvalId"
          class="pending-card"
          :title="`${t.agentName} 请求执行工具「${t.toolName}」`"
        >
          <p class="pending-countdown">
            {{ pendingCountdown(t.createdAt) }}（超时默认拒绝）
          </p>
          <pre class="tool-args">{{ JSON.stringify(t.arguments, null, 2) }}</pre>
          <n-space
            justify="space-between"
            align="center"
          >
            <n-checkbox v-model:checked="rememberApprovalChoices[t.approvalId]">
              记住选择：此工具对该 Agent 以后自动放行
            </n-checkbox>
            <n-space>
              <n-button @click="handleResolveToolApproval(t, false)">
                拒绝
              </n-button>
              <n-button
                type="primary"
                @click="handleResolveToolApproval(t, true)"
              >
                批准执行
              </n-button>
            </n-space>
          </n-space>
        </n-card>
      </div>

      <!-- 窄窗口/大字体时三栏挤不下，按容器宽度降级成两栏/单栏堆叠 -->
      <n-grid
        cols="1 860:2 1280:3"
        responsive="self"
        :x-gap="16"
        :y-gap="16"
        class="main-grid"
      >
        <n-gi>
          <n-card
            title="Agent 列表"
            class="panel-card"
            :bordered="false"
          >
            <template #header-extra>
              <n-space size="small">
                <n-button
                  size="small"
                  quaternary
                  :disabled="!workspace.currentWorkspace"
                  title="管理定时任务"
                  @click="openSchedulerPage"
                >
                  <template #icon>
                    <n-icon><AlarmOutline /></n-icon>
                  </template>
                </n-button>
                <n-button
                  size="small"
                  quaternary
                  :disabled="workspace.activeAgents.length === 0"
                  title="广播给所有 Agent"
                  @click="showBroadcastModal = true"
                >
                  <template #icon>
                    <n-icon><MegaphoneOutline /></n-icon>
                  </template>
                </n-button>
                <n-button
                  size="small"
                  type="primary"
                  @click="openCreateAgentModal"
                >
                  <template #icon>
                    <n-icon><Add /></n-icon>
                  </template>
                  添加 Agent
                </n-button>
              </n-space>
            </template>
            <n-list
              hoverable
              clickable
              class="agent-list"
            >
              <n-list-item
                v-for="agent in workspace.activeAgents"
                :key="agent.id"
                :class="{ selected: agent.id === selectedAgentId }"
                @click="selectedAgentId = agent.id"
              >
                <n-thing>
                  <template #header>
                    {{ agent.name }}
                    <n-tag
                      size="small"
                      :type="agent.role === 'main' ? 'warning' : 'default'"
                    >
                      {{ agent.role === "main" ? "主管" : "子Agent" }}
                    </n-tag>
                  </template>
                  <template #description>
                    {{ agent.provider }} / {{ agent.model }}
                  </template>
                </n-thing>
                <template #suffix>
                  <n-space
                    vertical
                    align="end"
                    size="small"
                  >
                    <n-tooltip
                      v-if="agent.status === 'error'"
                      trigger="hover"
                    >
                      <template #trigger>
                        <n-tag
                          size="small"
                          :type="statusMeta[agent.status].type"
                        >
                          {{ statusMeta[agent.status].label }}
                        </n-tag>
                      </template>
                      {{ workspace.latestErrorFor(agent.id) ?? "未知错误，请查看活动时间线" }}
                    </n-tooltip>
                    <n-tag
                      v-else
                      size="small"
                      :type="statusMeta[agent.status].type"
                    >
                      {{ statusMeta[agent.status].label }}
                    </n-tag>
                    <n-space size="small">
                      <n-button
                        v-if="agent.isolationMode === 'worktree'"
                        quaternary
                        size="tiny"
                        title="将已跟踪文件的修改应用到团队项目"
                        @click.stop="handleApplyWorktree(agent)"
                      >
                        应用修改
                      </n-button>
                      <n-popconfirm
                        v-if="agent.isolationMode === 'worktree'"
                        positive-text="放弃修改"
                        negative-text="取消"
                        @positive-click="handleDiscardWorktree(agent)"
                      >
                        <template #trigger>
                          <n-button quaternary size="tiny" @click.stop>放弃修改</n-button>
                        </template>
                        放弃此 worktree 的未提交修改？私有目录会保留。
                      </n-popconfirm>
                      <n-button
                        v-if="agent.status === 'paused' || agent.status === 'error'"
                        quaternary
                        circle
                        size="tiny"
                        :title="agent.status === 'error' ? '重试上次任务' : '恢复运行'"
                        @click.stop="handleResumeAgent(agent)"
                      >
                        <template #icon>
                          <n-icon>
                            <RefreshOutline v-if="agent.status === 'error'" />
                            <PlayOutline v-else />
                          </n-icon>
                        </template>
                      </n-button>
                      <n-button
                        v-else
                        quaternary
                        circle
                        size="tiny"
                        title="暂停（紧急停止）"
                        @click.stop="handlePauseAgent(agent.id)"
                      >
                        <template #icon>
                          <n-icon><PauseOutline /></n-icon>
                        </template>
                      </n-button>
                      <n-button
                        quaternary
                        circle
                        size="tiny"
                        title="编辑"
                        @click.stop="openEditAgentModal(agent)"
                      >
                        <template #icon>
                          <n-icon><PencilOutline /></n-icon>
                        </template>
                      </n-button>
                      <n-popconfirm
                        positive-text="删除"
                        negative-text="取消"
                        @positive-click="handleDeleteAgent(agent.id)"
                      >
                        <template #trigger>
                          <n-button
                            quaternary
                            circle
                            size="tiny"
                            type="error"
                            @click.stop
                          >
                            <template #icon>
                              <n-icon><TrashOutline /></n-icon>
                            </template>
                          </n-button>
                        </template>
                        确定删除 Agent「{{ agent.name }}」？
                      </n-popconfirm>
                    </n-space>
                  </n-space>
                </template>
              </n-list-item>
            </n-list>
            <n-empty
              v-if="workspace.activeAgents.length === 0"
              description="还没有 Agent"
              size="small"
            />
          </n-card>
        </n-gi>

        <n-gi>
          <n-card
            title="对话"
            class="panel-card"
            :bordered="false"
          >
            <template #header-extra>
              <n-space
                v-if="selectedAgent"
                align="center"
                size="small"
              >
                <TokenCount
                  :label="workspace.hasMoreMessages ? '已载入对话' : '当前对话'"
                  :count="agentTokenCount"
                  :description="workspace.hasMoreMessages
                    ? '估算值，仅统计已经加载且与当前 Agent 相关的消息'
                    : '估算值，仅统计当前 Agent 对话的可见文本'"
                  class="agent-token-count"
                />
                <n-button
                  size="small"
                  quaternary
                  title="查看/编辑工作备忘"
                  @click="openScratchpadModal"
                >
                  <template #icon>
                    <n-icon><DocumentTextOutline /></n-icon>
                  </template>
                </n-button>
                <n-button
                  size="small"
                  quaternary
                  title="刷新任务清单"
                  @click="loadAgentTasks"
                >
                  <template #icon>
                    <n-icon><RefreshOutline /></n-icon>
                  </template>
                </n-button>
              </n-space>
            </template>
            <n-empty
              v-if="!selectedAgent"
              description="选择一个 Agent 查看/发起对话"
            />
            <template v-else>
              <div
                v-if="agentTasks.length > 0"
                class="task-list"
              >
                <div
                  v-for="t in agentTasks"
                  :key="t.id"
                  class="task-item"
                >
                  <n-checkbox
                    :checked="t.done"
                    @update:checked="(v: boolean) => handleToggleTask(t.id, v)"
                  />
                  <span :class="{ 'task-done': t.done }">{{ t.content }}</span>
                </div>
              </div>
              <div
                ref="messageScrollRef"
                class="message-scroll"
                @scroll="handleMessageScroll"
              >
                <n-button
                  v-if="workspace.hasMoreMessages"
                  size="tiny"
                  quaternary
                  block
                  class="load-more-btn"
                  @click="workspace.loadMoreMessages"
                >
                  加载更早的消息
                </n-button>
                <ChatMessage
                  v-for="m in agentMessages"
                  :key="m.id"
                  :message="m"
                />
                <n-empty
                  v-if="agentMessages.length === 0"
                  description="还没有消息"
                  size="small"
                />
                <p
                  v-if="selectedAgent.status === 'running'"
                  class="running-indicator"
                >
                  「{{ selectedAgent.name }}」正在处理…
                </p>
              </div>
              <div
                v-if="attachedMsgImages.length > 0"
                class="attached-msg-images"
              >
                <n-tag
                  v-for="(img, idx) in attachedMsgImages"
                  :key="idx"
                  closable
                  size="small"
                  @close="attachedMsgImages.splice(idx, 1)"
                >
                  {{ img.name }}
                </n-tag>
              </div>
              <div class="message-input-row">
                <input
                  ref="msgImageInputRef"
                  type="file"
                  multiple
                  accept="image/*"
                  style="display: none"
                  @change="handleMsgImagesSelected"
                >
                <n-button
                  quaternary
                  @click="msgImageInputRef?.click()"
                >
                  <template #icon>
                    <n-icon><ImageOutline /></n-icon>
                  </template>
                </n-button>
                <n-input
                  v-model:value="newMessageContent"
                  type="textarea"
                  :autosize="{ minRows: 1, maxRows: 5 }"
                  placeholder="给这个 Agent 发消息，Enter 发送、Shift+Enter 换行..."
                  @keydown.enter="handleMessageKeydown"
                />
                <n-button
                  type="primary"
                  @click="handleSendMessage"
                >
                  <template #icon>
                    <n-icon><EnterOutline /></n-icon>
                  </template>
                </n-button>
              </div>
            </template>
          </n-card>
        </n-gi>

        <n-gi>
          <n-card
            title="活动时间线"
            class="panel-card"
            :bordered="false"
          >
            <template #header-extra>
              <n-select
                v-model:value="timelineFilter"
                :options="timelineFilterOptions"
                size="small"
                style="width: 110px"
              />
            </template>
            <div
              ref="timelineScrollRef"
              class="timeline-scroll"
              @scroll="handleTimelineScroll"
            >
              <n-button
                v-if="workspace.hasMoreLogs"
                size="tiny"
                quaternary
                block
                class="load-more-btn"
                @click="workspace.loadMoreLogs"
              >
                加载更早的记录
              </n-button>
              <n-timeline>
                <n-timeline-item
                  v-for="entry in timeline"
                  :key="entry.id"
                  :type="entry.type"
                  :title="entry.title"
                  :content="entry.content"
                  :time="formatTime(entry.createdAt)"
                />
              </n-timeline>
              <n-empty
                v-if="timeline.length === 0"
                description="还没有活动记录"
                size="small"
              />
            </div>
          </n-card>
        </n-gi>
      </n-grid>
    </template>

    <!-- 新建工作组 -->
    <n-modal
      v-model:show="showCreateWorkspaceModal"
      preset="card"
      title="新建工作组"
      style="width: 480px"
    >
      <n-form
        label-placement="left"
        label-width="110px"
      >
        <n-form-item
          label="名称"
          required
        >
          <n-input
            v-model:value="wsForm.name"
            placeholder="例如：产品文案小组"
          />
        </n-form-item>
        <n-form-item label="描述">
          <n-input
            v-model:value="wsForm.description"
            type="textarea"
            :rows="2"
            placeholder="简要描述这个工作组的用途（可选）"
          />
        </n-form-item>
        <n-form-item label="Agent 数量上限">
          <n-input-number
            v-model:value="wsForm.maxAgents"
            :min="1"
            :max="20"
          />
        </n-form-item>
        <n-form-item label="项目目录">
          <n-space vertical style="width: 100%">
            <n-input :value="wsForm.workingDirectory ?? ''" readonly placeholder="请选择团队项目目录" />
            <n-button @click="chooseWorkspaceDirectory">选择文件夹</n-button>
          </n-space>
        </n-form-item>
      </n-form>
      <template #footer>
        <n-space justify="end">
          <n-button @click="showCreateWorkspaceModal = false">
            取消
          </n-button>
          <n-button
            type="primary"
            @click="handleCreateWorkspace"
          >
            创建
          </n-button>
        </n-space>
      </template>
    </n-modal>

    <!-- 添加 Agent -->
    <n-modal
      v-model:show="showCreateAgentModal"
      preset="card"
      title="添加 Agent"
      style="width: 600px; max-height: 85vh"
      :content-style="{ overflowY: 'auto' }"
    >
      <n-form
        label-placement="left"
        label-width="100px"
      >
        <n-form-item
          label="名称"
          required
        >
          <n-input
            v-model:value="agentForm.name"
            placeholder="给这个 Agent 起个名字"
          />
        </n-form-item>
        <n-form-item label="角色">
          <n-radio-group v-model:value="agentForm.role">
            <n-radio value="main">
              主管 Agent
            </n-radio>
            <n-radio value="sub">
              子 Agent
            </n-radio>
          </n-radio-group>
        </n-form-item>
        <n-form-item label="文件权限">
          <n-radio-group v-model:value="agentForm.fileAccessMode">
            <n-radio value="none">无文件访问</n-radio>
            <n-radio value="read">只读项目；私有目录可编辑</n-radio>
            <n-radio value="write" :disabled="agentForm.role !== 'main'">可编辑整个项目</n-radio>
          </n-radio-group>
        </n-form-item>
        <n-form-item v-if="workspace.currentWorkspace?.workingDirectory && agentForm.role === 'sub'" label="隔离方式">
          <n-radio-group v-model:value="agentForm.isolationMode">
            <n-radio value="shared">私有目录</n-radio>
            <n-radio value="worktree">独立 Git worktree</n-radio>
          </n-radio-group>
        </n-form-item>
        <n-form-item label="API 配置" required>
          <n-select
            v-model:value="agentForm.apiConfigId"
            :options="settings.apiConfigOptions"
            placeholder="选择已保存的 API 配置"
          />
        </n-form-item>
        <n-form-item label="系统提示词">
          <n-input
            v-model:value="agentForm.systemPrompt"
            type="textarea"
            :rows="4"
            placeholder="这个 Agent 的职责说明..."
          />
        </n-form-item>
        <n-form-item label="思考模式">
          <n-space align="center">
            <n-switch v-model:value="agentForm.enableThinking" />
            <n-text
              depth="3"
              style="font-size: 12px"
            >
              开启后模型会先深度思考再回复，更费时间和 token，复杂任务再开
            </n-text>
          </n-space>
        </n-form-item>
        <n-form-item label="回传历史思考内容">
          <n-space align="center">
            <n-switch v-model:value="agentForm.includeThinkingHistory" />
            <n-text
              depth="3"
              style="font-size: 12px"
            >
              把历史消息里的思考过程一并回传给服务商，让它接着上次的推理继续想；只对官方支持这种用法的服务商生效（Anthropic、Kimi、DeepSeek、阿里云 Qwen3.6+、智谱 GLM、本地/自定义网关）。默认关闭：会增加每轮请求的输入 token
            </n-text>
          </n-space>
        </n-form-item>
        <n-form-item label="单次唤醒工具轮上限">
          <n-space align="center">
            <n-input-number
              v-model:value="agentForm.maxToolRounds"
              :min="1"
              :max="200"
              placeholder="默认 20"
              style="width: 120px"
            />
            <n-text
              depth="3"
              style="font-size: 12px"
            >
              一次唤醒最多执行多少轮工具调用；需要大量抓取/查询的 Agent 可调高。配额用完会强制它基于已有结果交卷
            </n-text>
          </n-space>
        </n-form-item>
        <n-form-item label="历史回放条数">
          <n-space align="center">
            <n-input-number
              v-model:value="agentForm.historyLimit"
              :min="1"
              :max="500"
              placeholder="默认 40"
              style="width: 120px"
            />
            <n-text
              depth="3"
              style="font-size: 12px"
            >
              每次唤醒回放最近多少条消息作为记忆；长任务 Agent 可调高（更多历史 = 更多 token 消耗）
            </n-text>
          </n-space>
        </n-form-item>
        <n-form-item label="单轮输出上限">
          <n-space align="center">
            <n-input-number
              v-model:value="agentForm.maxTokens"
              :min="256"
              :step="1024"
              placeholder="留空用默认"
              style="width: 140px"
            />
            <n-text
              depth="3"
              style="font-size: 12px"
            >
              单轮回复的最大输出 token 数；留空沿用各服务商的宽裕默认值
            </n-text>
          </n-space>
        </n-form-item>
        <n-form-item
          v-if="mcp.servers.length > 0"
          label="MCP 工具"
        >
          <n-checkbox-group v-model:value="agentForm.mcpServerIds">
            <n-space
              vertical
              size="small"
            >
              <n-checkbox
                v-for="s in mcp.servers"
                :key="s.id"
                :value="s.id"
                :label="s.name"
              />
            </n-space>
          </n-checkbox-group>
        </n-form-item>
        <n-form-item
          v-if="mcp.servers.length > 0"
          label="高风险工具需批准"
        >
          <n-space align="center">
            <n-switch v-model:value="agentForm.requireToolApproval" />
            <n-text
              depth="3"
              style="font-size: 12px"
            >
              开启后（默认），删除/写入/执行命令等高风险工具调用前需要你批准，其余工具照常自动放行；关闭则全部自动放行，风险自担
            </n-text>
          </n-space>
        </n-form-item>
        <n-form-item
          v-if="kb.knowledgeBases.length > 0"
          label="知识库"
        >
          <n-checkbox-group v-model:value="agentForm.knowledgeBaseIds">
            <n-space
              vertical
              size="small"
            >
              <n-checkbox
                v-for="item in kb.knowledgeBases"
                :key="item.id"
                :value="item.id"
                :label="item.name"
              />
            </n-space>
          </n-checkbox-group>
        </n-form-item>
        <template v-if="agentForm.knowledgeBaseIds.length > 0">
          <n-form-item label="检索 top_k">
            <n-input-number
              v-model:value="agentForm.ragTopK"
              :min="1"
              :max="20"
            />
          </n-form-item>
          <n-form-item label="检索模式">
            <n-select
              v-model:value="agentForm.ragRetrievalMode"
              :options="retrievalModeOptions"
            />
          </n-form-item>
          <n-form-item
            v-if="settings.rerankerApiConfigOptions.length > 0"
            label="Reranker"
          >
            <n-select
              v-model:value="agentForm.ragRerankerConfigId"
              :options="settings.rerankerApiConfigOptions"
              clearable
              placeholder="不启用精排（可选）"
            />
          </n-form-item>
          <n-form-item
            v-if="agentForm.ragRerankerConfigId"
            label="精排保留条数"
          >
            <n-input-number
              v-model:value="agentForm.ragRerankTopN"
              :min="1"
              :max="agentForm.ragTopK"
              placeholder="默认等于 top_k"
            />
          </n-form-item>
        </template>
        <n-form-item
          v-if="skills.skills.length > 0"
          label="Skill"
        >
          <n-checkbox-group v-model:value="agentForm.activeSkillIds">
            <n-space
              vertical
              size="small"
            >
              <n-checkbox
                v-for="sk in skills.skills"
                :key="sk.id"
                :value="sk.id"
                :label="sk.name"
              />
            </n-space>
          </n-checkbox-group>
        </n-form-item>
      </n-form>
      <template #footer>
        <n-space justify="end">
          <n-button @click="showCreateAgentModal = false">
            取消
          </n-button>
          <n-button
            type="primary"
            @click="handleCreateAgent"
          >
            添加
          </n-button>
        </n-space>
      </template>
    </n-modal>

    <!-- 编辑 Agent -->
    <n-modal
      v-model:show="showEditAgentModal"
      preset="card"
      title="编辑 Agent"
      style="width: 600px; max-height: 85vh"
      :content-style="{ overflowY: 'auto' }"
    >
      <n-form
        v-if="editAgentForm"
        label-placement="left"
        label-width="100px"
      >
        <n-form-item
          label="名称"
          required
        >
          <n-input
            v-model:value="editAgentForm.name"
            placeholder="给这个 Agent 起个名字"
          />
        </n-form-item>
        <n-form-item label="文件权限">
          <n-radio-group v-model:value="editAgentForm.fileAccessMode">
            <n-radio value="none">无文件访问</n-radio>
            <n-radio value="read">只读项目；私有目录可编辑</n-radio>
            <n-radio value="write" :disabled="selectedAgent?.role !== 'main'">可编辑整个项目</n-radio>
          </n-radio-group>
        </n-form-item>
        <n-form-item
          label="API 配置"
          required
        >
          <n-select
            v-model:value="editAgentForm.apiConfigId"
            :options="settings.apiConfigOptions"
            placeholder="选择已保存的 API 配置"
          />
        </n-form-item>
        <n-form-item label="系统提示词">
          <n-input
            v-model:value="editAgentForm.systemPrompt"
            type="textarea"
            :rows="4"
            placeholder="这个 Agent 的职责说明..."
          />
        </n-form-item>
        <n-form-item label="思考模式">
          <n-space align="center">
            <n-switch v-model:value="editAgentForm.enableThinking" />
            <n-text
              depth="3"
              style="font-size: 12px"
            >
              开启后模型会先深度思考再回复，更费时间和 token，复杂任务再开
            </n-text>
          </n-space>
        </n-form-item>
        <n-form-item label="回传历史思考内容">
          <n-space align="center">
            <n-switch v-model:value="editAgentForm.includeThinkingHistory" />
            <n-text
              depth="3"
              style="font-size: 12px"
            >
              把历史消息里的思考过程一并回传给服务商，让它接着上次的推理继续想；只对官方支持这种用法的服务商生效（Anthropic、Kimi、DeepSeek、阿里云 Qwen3.6+、智谱 GLM、本地/自定义网关）。默认关闭：会增加每轮请求的输入 token
            </n-text>
          </n-space>
        </n-form-item>
        <n-form-item label="单次唤醒工具轮上限">
          <n-space align="center">
            <n-input-number
              v-model:value="editAgentForm.maxToolRounds"
              :min="1"
              :max="200"
              placeholder="默认 20"
              style="width: 120px"
            />
            <n-text
              depth="3"
              style="font-size: 12px"
            >
              一次唤醒最多执行多少轮工具调用；需要大量抓取/查询的 Agent 可调高。配额用完会强制它基于已有结果交卷
            </n-text>
          </n-space>
        </n-form-item>
        <n-form-item label="历史回放条数">
          <n-space align="center">
            <n-input-number
              v-model:value="editAgentForm.historyLimit"
              :min="1"
              :max="500"
              placeholder="默认 40"
              style="width: 120px"
            />
            <n-text
              depth="3"
              style="font-size: 12px"
            >
              每次唤醒回放最近多少条消息作为记忆；长任务 Agent 可调高（更多历史 = 更多 token 消耗）
            </n-text>
          </n-space>
        </n-form-item>
        <n-form-item label="单轮输出上限">
          <n-space align="center">
            <n-input-number
              v-model:value="editAgentForm.maxTokens"
              :min="256"
              :step="1024"
              placeholder="留空用默认"
              style="width: 140px"
            />
            <n-text
              depth="3"
              style="font-size: 12px"
            >
              单轮回复的最大输出 token 数；留空沿用各服务商的宽裕默认值
            </n-text>
          </n-space>
        </n-form-item>
        <n-form-item
          v-if="editAgentForm.toolWhitelist.length > 0"
          label="工具放行白名单"
        >
          <n-space vertical>
            <n-space>
              <n-tag
                v-for="tool in editAgentForm.toolWhitelist"
                :key="tool"
                closable
                @close="editAgentForm.toolWhitelist = editAgentForm.toolWhitelist.filter((t) => t !== tool)"
              >
                {{ tool }}
              </n-tag>
            </n-space>
            <n-text
              depth="3"
              style="font-size: 12px"
            >
              名单内的高风险工具对该 Agent 自动放行（审批卡片勾选"记住选择"后加入）；点 × 撤销后保存生效
            </n-text>
          </n-space>
        </n-form-item>
        <n-form-item
          v-if="mcp.servers.length > 0"
          label="MCP 工具"
        >
          <n-checkbox-group v-model:value="editAgentForm.mcpServerIds">
            <n-space
              vertical
              size="small"
            >
              <n-checkbox
                v-for="s in mcp.servers"
                :key="s.id"
                :value="s.id"
                :label="s.name"
              />
            </n-space>
          </n-checkbox-group>
        </n-form-item>
        <n-form-item
          v-if="mcp.servers.length > 0"
          label="高风险工具需批准"
        >
          <n-space align="center">
            <n-switch v-model:value="editAgentForm.requireToolApproval" />
            <n-text
              depth="3"
              style="font-size: 12px"
            >
              开启后（默认），删除/写入/执行命令等高风险工具调用前需要你批准，其余工具照常自动放行；关闭则全部自动放行，风险自担
            </n-text>
          </n-space>
        </n-form-item>
        <n-form-item
          v-if="kb.knowledgeBases.length > 0"
          label="知识库"
        >
          <n-checkbox-group v-model:value="editAgentForm.knowledgeBaseIds">
            <n-space
              vertical
              size="small"
            >
              <n-checkbox
                v-for="item in kb.knowledgeBases"
                :key="item.id"
                :value="item.id"
                :label="item.name"
              />
            </n-space>
          </n-checkbox-group>
        </n-form-item>
        <template v-if="editAgentForm.knowledgeBaseIds.length > 0">
          <n-form-item label="检索 top_k">
            <n-input-number
              v-model:value="editAgentForm.ragTopK"
              :min="1"
              :max="20"
            />
          </n-form-item>
          <n-form-item label="检索模式">
            <n-select
              v-model:value="editAgentForm.ragRetrievalMode"
              :options="retrievalModeOptions"
            />
          </n-form-item>
          <n-form-item
            v-if="settings.rerankerApiConfigOptions.length > 0"
            label="Reranker"
          >
            <n-select
              v-model:value="editAgentForm.ragRerankerConfigId"
              :options="settings.rerankerApiConfigOptions"
              clearable
              placeholder="不启用精排（可选）"
            />
          </n-form-item>
          <n-form-item
            v-if="editAgentForm.ragRerankerConfigId"
            label="精排保留条数"
          >
            <n-input-number
              v-model:value="editAgentForm.ragRerankTopN"
              :min="1"
              :max="editAgentForm.ragTopK"
              placeholder="默认等于 top_k"
            />
          </n-form-item>
        </template>
        <n-form-item
          v-if="skills.skills.length > 0"
          label="Skill"
        >
          <n-checkbox-group v-model:value="editAgentForm.activeSkillIds">
            <n-space
              vertical
              size="small"
            >
              <n-checkbox
                v-for="sk in skills.skills"
                :key="sk.id"
                :value="sk.id"
                :label="sk.name"
              />
            </n-space>
          </n-checkbox-group>
        </n-form-item>
      </n-form>
      <template #footer>
        <n-space justify="end">
          <n-button @click="showEditAgentModal = false">
            取消
          </n-button>
          <n-button
            type="primary"
            @click="handleUpdateAgent"
          >
            保存
          </n-button>
        </n-space>
      </template>
    </n-modal>

    <!-- 广播消息 -->
    <n-modal
      v-model:show="showBroadcastModal"
      preset="card"
      title="广播给所有 Agent"
      style="width: 480px"
    >
      <n-input
        v-model:value="broadcastContent"
        type="textarea"
        :rows="3"
        placeholder="这条消息会发给工作组里的每一个 Agent..."
      />
      <template #footer>
        <n-space justify="end">
          <n-button @click="showBroadcastModal = false">
            取消
          </n-button>
          <n-button
            type="primary"
            @click="handleBroadcastSend"
          >
            发送
          </n-button>
        </n-space>
      </template>
    </n-modal>

    <!-- Agent 工作备忘（scratchpad）：Agent 跨唤醒的私人记忆，用户可查看/修改/清空 -->
    <n-modal
      v-model:show="showScratchpadModal"
      preset="card"
      :title="`「${selectedAgent?.name ?? ''}」的工作备忘`"
      style="width: 560px"
    >
      <n-text
        depth="3"
        style="font-size: 12px; display: block; margin-bottom: 8px"
      >
        这是这个 Agent 自己维护的跨唤醒记忆（每次唤醒都会拼进它的系统提示词）。它记了什么、有没有记偏，你可以在这里直接查看和修正。
      </n-text>
      <n-input
        v-model:value="scratchpadDraft"
        type="textarea"
        :autosize="{ minRows: 6, maxRows: 16 }"
        placeholder="备忘为空。可以直接替 Agent 写一些它该记住的背景信息..."
      />
      <template #footer>
        <n-space justify="space-between">
          <n-popconfirm
            positive-text="清空"
            negative-text="取消"
            @positive-click="handleClearScratchpad"
          >
            <template #trigger>
              <n-button quaternary>
                清空备忘
              </n-button>
            </template>
            确定清空「{{ selectedAgent?.name }}」的工作备忘？它下次唤醒时将不再记得这些内容。
          </n-popconfirm>
          <n-space>
            <n-button @click="showScratchpadModal = false">
              关闭
            </n-button>
            <n-button
              type="primary"
              @click="handleSaveScratchpad"
            >
              保存
            </n-button>
          </n-space>
        </n-space>
      </template>
    </n-modal>
  </div>
</template>

<style scoped lang="scss">
.agent-team-view {
  height: 100%;
  padding: 3rem 2.5rem 8rem;
  overflow-y: auto;
  background: $bg;
}

.page-header {
  display: flex;
  align-items: flex-end;
  justify-content: space-between;
  margin-bottom: 3rem;
  padding-bottom: 1.5rem;
  border-bottom: $border;
}

.header-left {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 0.75rem;
}

.workspace-token-count,
.agent-token-count {
  padding-right: 12px;
  border-right: $border-faint;
}

.page-title {
  font-family: $font-serif;
  font-size: 2rem;
  font-weight: 700;
  line-height: $leading-display;
  color: $ink;
}

.pending-section {
  display: flex;
  flex-direction: column;
  gap: 12px;
  margin-bottom: 20px;
}

.pending-card {
  border-left: 2px solid $ink;
}

// 待处理卡片的超时倒计时：小号浅色文字，别抢卡片正文的注意力。
.pending-countdown {
  margin: 0 0 8px;
  font-size: $label-size;
  letter-spacing: 0.05em;
  color: $ink-faint;
}

// 提问卡片的回答行：多行输入占满剩余宽度，按钮贴底对齐。
.answer-row {
  display: flex;
  gap: 8px;
  align-items: flex-end;

  .n-input {
    flex: 1;
  }
}

.main-grid {
  align-items: stretch;
}

.panel-card {
  height: calc(100vh - 22rem);
  min-height: 26rem;
  display: flex;
  flex-direction: column;

  :deep(.n-card-content) {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  // 卡片标题不能换行——header-extra 里放的图标/按钮一多，flex 布局会把标题
  // 挤到极窄，逐字换行成竖排。标题优先保留完整宽度，header-extra 自己收窄。
  :deep(.n-card-header__main) {
    white-space: nowrap;
    flex-shrink: 0;
  }
  :deep(.n-card-header__extra) {
    min-width: 0;
  }
}

.load-more-btn {
  margin-bottom: 8px;
  color: $ink-faint;
}

.running-indicator {
  padding: 4px 0;
  font-size: $label-size;
  color: $ink-faint;
  transition: opacity $duration $ease;
}

.tool-args {
  font-family: $font-mono;
  font-size: 0.75rem;
  color: $ink-soft;
  background: $surface;
  padding: 8px;
  margin: 0 0 8px;
  overflow-x: auto;
  white-space: pre-wrap;
  word-break: break-word;
}

.task-list {
  border-bottom: $border-faint;
  padding-bottom: 8px;
  margin-bottom: 8px;
  max-height: 8rem;
  overflow-y: auto;
}

.task-item {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 2px 0;
  font-size: 0.85rem;
}

.task-done {
  color: $ink-faint;
  text-decoration: line-through;
}

.agent-list {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
}

.agent-list :deep(.n-list-item.selected) {
  background: $surface;
}

.message-scroll {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  margin-bottom: 12px;
}

.attached-msg-images {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  padding: 4px 0;
}

.message-input-row {
  display: flex;
  gap: 8px;
  align-items: flex-end;

  .n-input {
    flex: 1;
  }
}

.timeline-scroll {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
}
</style>
