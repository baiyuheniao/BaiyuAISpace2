<!-- This Source Code Form is subject to the terms of the Mozilla Public
   - License, v. 2.0. If a copy of the MPL was not distributed with this
   - file, You can obtain one at https://mozilla.org/MPL/2.0/. -->

<!--
  SettingsView.vue - 设置视图

  页面外壳：标题 + 各设置卡片组件（见 ./settings/）。
  - LlmConfigCard / EmbeddingConfigCard / RerankerConfigCard：三类模型 API 配置，各自带新建/编辑弹窗
  - GeneralSettingsCard：外观、聊天显示、对话与工具、系统行为、安全与数据
  - AboutCard：版本信息、检测最新版本、导出日志
-->

<script setup lang="ts">
import { NLayout, NLayoutContent, NText } from "naive-ui";
import LlmConfigCard from "./settings/LlmConfigCard.vue";
import EmbeddingConfigCard from "./settings/EmbeddingConfigCard.vue";
import RerankerConfigCard from "./settings/RerankerConfigCard.vue";
import GeneralSettingsCard from "./settings/GeneralSettingsCard.vue";
import AboutCard from "./settings/AboutCard.vue";
</script>

<template>
  <!-- 设置主布局容器 -->
  <n-layout class="settings-view">
    <!-- 设置内容区域 -->
    <n-layout-content
      :native-scrollbar="false"
      class="settings-content"
    >
      <div class="settings-container">
        <!-- 页面标题 -->
        <header class="page-header enter-up">
          <span class="eyebrow">Settings</span>
          <h1 class="page-title">
            设置
          </h1>
        </header>

<<<<<<< HEAD
        <LlmConfigCard />
        <EmbeddingConfigCard />
        <RerankerConfigCard />
        <GeneralSettingsCard />
        <AboutCard />
=======
        <!-- LLM API 配置卡片 -->
        <n-card
          class="settings-card"
          :bordered="false"
        >
          <!-- 卡片标题 -->
          <template #header>
            <div class="card-header">
              <n-icon
                :size="20"
                depth="3"
              >
                <KeyOutline />
              </n-icon>
              <span>对话模型 API 配置</span>
              <!-- 新建配置按钮 -->
              <n-button
                type="primary"
                size="small"
                @click="openCreateModal"
              >
                <template #icon>
                  <n-icon><Add /></n-icon>
                </template>
                新建配置
              </n-button>
            </div>
          </template>

          <!-- 配置列表 -->
          <n-list
            v-if="settings.apiConfigs.length > 0"
            hoverable
            clickable
          >
            <!-- 遍历显示每个配置 -->
            <n-list-item 
              v-for="config in settings.apiConfigs" 
              :key="config.id"
              @click="handleSetActive(config.id)"
            >
              <n-thing>
                <!-- 配置名称 -->
                <template #header>
                  <n-space align="center">
                    <span>{{ config.name }}</span>
                    <!-- 当前使用标签 -->
                    <n-tag 
                      v-if="config.id === settings.activeConfigId" 
                      type="success" 
                      size="small"
                    >
                      当前使用
                    </n-tag>
                  </n-space>
                </template>
                
                <!-- 配置描述 -->
                <template #description>
                  <n-space
                    vertical
                    size="small"
                  >
                    <n-text depth="3">
                      <n-icon
                        :size="14"
                        style="margin-right: 4px;"
                      >
                        <CubeOutline />
                      </n-icon>
                      模型: {{ config.model }}
                    </n-text>
                    <n-text depth="3">
                      <n-icon
                        :size="14"
                        style="margin-right: 4px;"
                      >
                        <LinkOutline />
                      </n-icon>
                      {{ PRESET_PROVIDERS[config.provider]?.name || config.provider }}
                    </n-text>
                  </n-space>
                </template>
                
                <!-- 操作按钮 -->
                <template #header-extra>
                  <n-space>
                    <!-- 编辑按钮 -->
                    <n-button
                      quaternary
                      circle
                      size="small"
                      @click.stop="openEditModal(config)"
                    >
                      <template #icon>
                        <n-icon><CreateOutline /></n-icon>
                      </template>
                    </n-button>
                    <!-- 删除按钮 -->
                    <n-popconfirm 
                      positive-text="删除"
                      negative-text="取消"
                      @positive-click="handleDelete(config.id)"
                    >
                      <template #trigger>
                        <n-button
                          quaternary
                          circle
                          size="small"
                          type="error"
                          @click.stop
                        >
                          <template #icon>
                            <n-icon><TrashOutline /></n-icon>
                          </template>
                        </n-button>
                      </template>
                      确定删除配置 "{{ config.name }}"？
                    </n-popconfirm>
                  </n-space>
                </template>
              </n-thing>
            </n-list-item>
          </n-list>

          <!-- 空状态 -->
          <n-empty
            v-else
            description="暂无 API 配置"
          />

          <!-- 卡片底部提示 -->
          <template
            v-if="settings.apiConfigs.length > 0"
            #footer
          >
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
              API Key 使用系统密钥链加密存储（Windows Credential / macOS Keychain / Linux Secret Service）
            </n-text>
          </template>
        </n-card>

        <!-- Embedding API 配置卡片 -->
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
                <DocumentTextOutline />
              </n-icon>
              <span>Embedding 向量模型 API 配置</span>
              <n-button
                type="primary"
                size="small"
                @click="openEmbeddingCreateModal"
              >
                <template #icon>
                  <n-icon><Add /></n-icon>
                </template>
                新建配置
              </n-button>
            </div>
          </template>

          <!-- Embedding 配置列表 -->
          <n-list
            v-if="settings.embeddingApiConfigs.length > 0"
            hoverable
            clickable
          >
            <n-list-item 
              v-for="config in settings.embeddingApiConfigs" 
              :key="config.id"
              @click="handleSetEmbeddingActive(config.id)"
            >
              <n-thing>
                <template #header>
                  <n-space align="center">
                    <span>{{ config.name }}</span>
                    <n-tag 
                      v-if="config.id === settings.activeEmbeddingApiConfigId" 
                      type="success" 
                      size="small"
                    >
                      当前使用
                    </n-tag>
                  </n-space>
                </template>
                <template #description>
                  <n-space
                    vertical
                    size="small"
                  >
                    <n-text depth="3">
                      <n-icon
                        :size="14"
                        style="margin-right: 4px;"
                      >
                        <CubeOutline />
                      </n-icon>
                      模型: {{ config.model }}
                    </n-text>
                    <n-text depth="3">
                      <n-icon
                        :size="14"
                        style="margin-right: 4px;"
                      >
                        <LinkOutline />
                      </n-icon>
                      {{ PRESET_PROVIDERS[config.provider]?.name || config.provider }}
                    </n-text>
                  </n-space>
                </template>
                <template #header-extra>
                  <n-space>
                    <n-button
                      quaternary
                      circle
                      size="small"
                      @click.stop="openEmbeddingEditModal(config)"
                    >
                      <template #icon>
                        <n-icon><CreateOutline /></n-icon>
                      </template>
                    </n-button>
                    <n-popconfirm 
                      positive-text="删除"
                      negative-text="取消"
                      @positive-click="handleEmbeddingDelete(config.id)"
                    >
                      <template #trigger>
                        <n-button
                          quaternary
                          circle
                          size="small"
                          type="error"
                          @click.stop
                        >
                          <template #icon>
                            <n-icon><TrashOutline /></n-icon>
                          </template>
                        </n-button>
                      </template>
                      确定删除 Embedding API 配置 "{{ config.name }}"？
                    </n-popconfirm>
                  </n-space>
                </template>
              </n-thing>
            </n-list-item>
          </n-list>

          <n-empty
            v-else
            description="暂无 Embedding API 配置"
          />

          <template
            v-if="settings.embeddingApiConfigs.length > 0"
            #footer
          >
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
              Embedding API 用于知识库的文档向量化和检索查询
            </n-text>
          </template>
        </n-card>

        <!-- Reranker API 配置卡片 -->
        <n-card
          class="settings-card"
          :bordered="false"
        >
          <template #header>
            <div class="card-header">
              <n-icon :size="20" depth="3">
                <CubeOutline />
              </n-icon>
              <span>Reranker 精排模型 API 配置</span>
              <n-button type="primary" size="small" @click="openRerankerCreateModal">
                <template #icon><n-icon><Add /></n-icon></template>
                新建配置
              </n-button>
            </div>
          </template>

          <n-list v-if="settings.rerankerApiConfigs.length > 0" hoverable clickable>
            <n-list-item
              v-for="config in settings.rerankerApiConfigs"
              :key="config.id"
            >
              <n-thing>
                <template #header>
                  <span>{{ config.name }}</span>
                </template>
                <template #description>
                  <n-space vertical size="small">
                    <n-text depth="3">
                      <n-icon :size="14" style="margin-right: 4px;"><CubeOutline /></n-icon>
                      模型: {{ config.model }}
                    </n-text>
                    <n-text depth="3">
                      <n-icon :size="14" style="margin-right: 4px;"><LinkOutline /></n-icon>
                      {{ config.baseUrl }}
                    </n-text>
                  </n-space>
                </template>
                <template #header-extra>
                  <n-space>
                    <n-button quaternary circle size="small" @click.stop="openRerankerEditModal(config)">
                      <template #icon><n-icon><CreateOutline /></n-icon></template>
                    </n-button>
                    <n-popconfirm positive-text="删除" negative-text="取消" @positive-click="handleRerankerDelete(config.id)">
                      <template #trigger>
                        <n-button quaternary circle size="small" type="error" @click.stop>
                          <template #icon><n-icon><TrashOutline /></n-icon></template>
                        </n-button>
                      </template>
                      确定删除 Reranker 配置 "{{ config.name }}"？
                    </n-popconfirm>
                  </n-space>
                </template>
              </n-thing>
            </n-list-item>
          </n-list>

          <n-empty v-else description="暂无 Reranker 配置" />

          <template v-if="settings.rerankerApiConfigs.length > 0" #footer>
            <n-text depth="3" style="font-size: 12px;">
              <n-icon :size="12" style="margin-right: 4px;"><CheckmarkCircle /></n-icon>
              Reranker 用于对 RAG 检索结果进行二次精排，兼容 Cohere / Jina / Voyage 等 API 格式
            </n-text>
          </template>
        </n-card>

        <!-- 通用设置卡片 -->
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
                <SettingsOutline />
              </n-icon>
              <span>通用设置</span>
            </div>
          </template>

          <div class="settings-group-title">外观</div>

          <div class="general-setting-item">
            <div class="general-setting-text">
              <span class="general-setting-label">显示模式</span>
              <n-text depth="3" style="font-size: 12px;">
                深色模式沿用黑白编辑风格；选择“跟随系统”会在系统外观变化时自动切换。
              </n-text>
            </div>
            <n-select
              :value="settings.themeMode"
              :options="themeModeOptions"
              placeholder="请选择显示模式"
              style="width: 180px;"
              @update:value="handleThemeModeChange"
            />
          </div>

          <div class="general-setting-item">
            <div class="general-setting-text">
              <span class="general-setting-label">色调</span>
              <n-text depth="3" style="font-size: 12px;">
                高对比度为纯黑纯白（#000000 + #FFFFFF）；正常色调整体仍是黑白灰，但明暗反差更柔和，对散光和敏感眼更友好。浅色与深色模式会分别适配。
              </n-text>
            </div>
            <n-select
              :value="settings.colorTone"
              :options="colorToneOptions"
              placeholder="请选择色调"
              style="width: 180px;"
              @update:value="handleColorToneChange"
            />
          </div>

          <div class="general-setting-item">
            <div class="general-setting-text">
              <span class="general-setting-label">字体大小</span>
              <n-text depth="3" style="font-size: 12px;">
                调整软件的基础字号；修改后会立即应用，并在下次启动时保留。
              </n-text>
            </div>
            <n-select
              :value="settings.fontSize"
              :options="fontSizeOptions"
              placeholder="请选择字体大小"
              style="width: 180px;"
              @update:value="handleFontSizeChange"
            />
          </div>

          <div class="general-setting-item">
            <div class="general-setting-text">
              <span class="general-setting-label">显示侧边栏内部框线</span>
              <n-text
                depth="3"
                style="font-size: 12px;"
              >
                开启后显示 Logo、新建对话、导航和底部区域的装饰框线；关闭时使用更简洁的无框线侧边栏。
              </n-text>
            </div>
            <n-switch v-model:value="settings.sidebarInternalBordersEnabled" />
          </div>

          <div class="general-setting-item">
            <div class="general-setting-text">
              <span class="general-setting-label">消息内容宽度</span>
              <n-text depth="3" style="font-size: 12px;">聊天页消息列表的最大内容宽度（像素）。</n-text>
            </div>
            <n-input-number
              v-model:value="settings.chatContentWidth"
              :min="480"
              :max="2000"
              style="width: 130px"
            >
              <template #suffix>px</template>
            </n-input-number>
          </div>

          <div class="general-setting-item">
            <div class="general-setting-text">
              <span class="general-setting-label">输入框聚焦时上浮</span>
              <n-text depth="3" style="font-size: 12px;">输入框获得焦点时轻微上浮并显示阴影；关闭后保持静止。</n-text>
            </div>
            <n-switch v-model:value="settings.inputFocusLiftEnabled" />
          </div>

          <div class="general-setting-item">
            <div class="general-setting-text">
              <span class="general-setting-label">消息体显示边框</span>
              <n-text depth="3" style="font-size: 12px;">每条消息的正文卡片是否显示细边框。</n-text>
            </div>
            <n-switch v-model:value="settings.messageBorderEnabled" />
          </div>

          <div class="general-setting-item">
            <div class="general-setting-text">
              <span class="general-setting-label">默认启用 MCP 工具</span>
              <n-text depth="3" style="font-size: 12px;">
                开启后，每次启动软件时聊天页侧边栏的「MCP 工具」默认为开；聊天页内仍可临时切换，不影响此默认值。
              </n-text>
            </div>
            <n-switch v-model:value="settings.chatMcpDefaultEnabled" />
          </div>

          <div class="general-setting-item">
            <div class="general-setting-text">
              <span class="general-setting-label">默认允许模型自主调用 Skill</span>
              <n-text depth="3" style="font-size: 12px;">
                开启后，每次启动软件时聊天页侧边栏的「模型可自主调用 Skill」默认为开；聊天页内仍可临时切换，不影响此默认值。
              </n-text>
            </div>
            <n-switch v-model:value="settings.chatSkillAutonomyDefaultEnabled" />
          </div>

          <div class="settings-group-title">聊天显示</div>

          <div class="general-setting-item">
            <div class="general-setting-text">
              <span class="general-setting-label">AI 头像</span>
              <n-text depth="3" style="font-size: 12px;">填 http(s) 链接，或点右侧按钮选本地图片；留空使用默认 Logo。</n-text>
            </div>
            <n-space
              align="center"
              :size="8"
            >
              <n-input
                v-model:value="settings.aiAvatar"
                placeholder="图片 URL 或 data URL"
                style="width: 300px"
              />
              <n-button
                size="small"
                @click="pickAvatar('ai')"
              >
                选择本地图片
              </n-button>
            </n-space>
          </div>

          <div class="general-setting-item">
            <div class="general-setting-text">
              <span class="general-setting-label">用户头像</span>
              <n-text depth="3" style="font-size: 12px;">填 http(s) 链接，或点右侧按钮选本地图片；留空使用默认 Logo。</n-text>
            </div>
            <n-space
              align="center"
              :size="8"
            >
              <n-input
                v-model:value="settings.userAvatar"
                placeholder="图片 URL 或 data URL"
                style="width: 300px"
              />
              <n-button
                size="small"
                @click="pickAvatar('user')"
              >
                选择本地图片
              </n-button>
            </n-space>
          </div>

          <div class="general-setting-item">
            <div class="general-setting-text">
              <span class="general-setting-label">AI 显示名</span>
              <n-text depth="3" style="font-size: 12px;">聊天中 AI 消息的作者名。</n-text>
            </div>
            <n-input
              v-model:value="settings.aiName"
              placeholder="BAI"
              style="width: 180px"
            />
          </div>

          <div class="general-setting-item">
            <div class="general-setting-text">
              <span class="general-setting-label">用户显示名</span>
              <n-text depth="3" style="font-size: 12px;">聊天中你自己消息的作者名。</n-text>
            </div>
            <n-input
              v-model:value="settings.userName"
              placeholder="用户"
              style="width: 180px"
            />
          </div>

          <div class="settings-group-title">对话与工具</div>

          <div class="general-setting-item">
            <div class="general-setting-text">
              <span class="general-setting-label">内置文件工具限制</span>
              <n-text depth="3" style="font-size: 12px;">控制单次读取、目录列表和搜索的返回量；超出上限时工具会明确提示。</n-text>
            </div>
            <n-space>
              <n-input-number v-model:value="settings.fileReadLimitMb" placeholder="读取上限" :min="1" :max="16" style="width: 120px"><template #suffix>MB</template></n-input-number>
              <n-input-number v-model:value="settings.fileListLimit" placeholder="列表条数" :min="10" :max="5000" style="width: 120px"><template #suffix>条</template></n-input-number>
              <n-input-number v-model:value="settings.fileSearchLimit" placeholder="搜索条数" :min="10" :max="1000" style="width: 120px"><template #suffix>条</template></n-input-number>
            </n-space>
          </div>

          <div class="general-setting-item general-setting-item--stack">
            <div class="general-setting-text">
              <span class="general-setting-label">全局 System Prompt</span>
              <n-text
                depth="3"
                style="font-size: 12px;"
              >
                对之后发送的每条新消息生效，会自动附加到对话的系统消息中，用于统一设定模型的身份、语气或回答规范；留空则不附加。已发送的历史消息不受影响。
              </n-text>
            </div>
            <n-input
              v-model:value="settings.systemPrompt"
              type="textarea"
              placeholder="例如：你是一个简洁、专业的助手，优先给出可执行的建议，避免空泛的客套话。"
              :autosize="{ minRows: 3, maxRows: 8 }"
            />
          </div>

          <div class="general-setting-item">
            <div class="general-setting-text">
              <span class="general-setting-label">请求失败自动重试</span>
              <n-text
                depth="3"
                style="font-size: 12px;"
              >
                当服务商返回限流或过载类错误（如 429、模型引擎过载）时，自动按此配置重试。重试次数设为 0 即关闭自动重试。
              </n-text>
            </div>
            <n-space
              align="center"
              :size="12"
            >
              <n-input-number
                v-model:value="settings.retryCount"
                placeholder="重试次数"
                :min="0"
                :max="10"
                style="width: 140px;"
              >
                <template #suffix>
                  次
                </template>
              </n-input-number>
              <n-input-number
                v-model:value="settings.retryIntervalSecs"
                placeholder="重试间隔"
                :min="1"
                :max="60"
                style="width: 140px;"
              >
                <template #suffix>
                  秒
                </template>
              </n-input-number>
            </n-space>
          </div>

          <div class="general-setting-item">
            <div class="general-setting-text">
              <span class="general-setting-label">最大工具调用轮数</span>
              <n-text depth="3" style="font-size: 12px;">
                普通 Chat 在一次回答中最多连续调用工具的轮数。达到上限后，模型会基于已获得的结果收尾并说明未完成项。
              </n-text>
            </div>
            <n-input-number
              v-model:value="settings.maxToolRounds"
              placeholder="请输入 1–100"
              :min="1"
              :max="100"
              style="width: 140px;"
            >
              <template #suffix>轮</template>
            </n-input-number>
          </div>

          <div class="settings-group-title">系统行为</div>

          <div class="general-setting-item">
            <div class="general-setting-text">
              <span class="general-setting-label">关闭窗口时最小化到系统托盘</span>
              <n-text
                depth="3"
                style="font-size: 12px;"
              >
                开启后，点击窗口右上角的关闭按钮只会隐藏窗口，程序继续在系统托盘运行；需从托盘图标菜单选择“退出程序”才会真正结束。关闭后，点击关闭按钮将直接退出程序。
              </n-text>
            </div>
            <n-switch
              :value="settings.closeToTray"
              @update:value="handleCloseToTrayChange"
            />
          </div>

          <div class="general-setting-item">
            <div class="general-setting-text">
              <span class="general-setting-label">默认启动窗口模式</span>
              <n-text
                depth="3"
                style="font-size: 12px;"
              >
                选择首次启动或重新选择模式后的打开方式。软件会自动记住上次的窗口位置、尺寸、最大化和全屏状态；之后启动时优先恢复该状态。
              </n-text>
            </div>
            <n-select
              :value="settings.startupWindowMode"
              :options="startupWindowModeOptions"
              placeholder="请选择默认启动窗口模式"
              style="width: 180px;"
              @update:value="handleStartupWindowModeChange"
            />
          </div>

          <div class="general-setting-item">
            <div class="general-setting-text">
              <span class="general-setting-label">报错声音提醒</span>
              <n-text
                depth="3"
                style="font-size: 12px;"
              >
                报错弹窗始终会显示。选择“仅严重错误”时，只有后台 Agent 中断、本地保存失败等需要立即介入的问题会响；选择“所有错误”后，普通操作失败也会响。
              </n-text>
            </div>
            <n-select
              :value="settings.errorSoundLevel"
              :options="errorSoundLevelOptions"
              placeholder="请选择报错声音等级"
              style="width: 180px;"
              @update:value="handleErrorSoundLevelChange"
            />
          </div>

          <div class="general-setting-item">
            <div class="general-setting-text">
              <span class="general-setting-label">从托盘唤起窗口的快捷键</span>
              <n-text
                depth="3"
                style="font-size: 12px;"
              >
                在任意界面按下该组合键，即可把最小化到托盘的窗口唤回桌面。点击右侧按钮后按下新的组合键即可修改，按 Esc 取消录制。
              </n-text>
            </div>
            <n-space
              align="center"
              :size="12"
            >
              <n-tag size="medium">
                {{ settings.showHotkey }}
              </n-tag>
              <n-button
                size="small"
                :type="recordingHotkeyTarget === 'show' ? 'warning' : 'default'"
                @click="startRecordingHotkey('show')"
              >
                {{ recordingHotkeyTarget === 'show' ? '请按下组合键…' : '修改快捷键' }}
              </n-button>
            </n-space>
          </div>

          <div class="general-setting-item">
            <div class="general-setting-text">
              <span class="general-setting-label">新建会话的快捷键</span>
              <n-text
                depth="3"
                style="font-size: 12px;"
              >
                在应用窗口获得焦点时按下该组合键，即可快速开始一个新对话。点击右侧按钮后按下新的组合键即可修改，按 Esc 取消录制。
              </n-text>
            </div>
            <n-space
              align="center"
              :size="12"
            >
              <n-tag size="medium">
                {{ settings.newSessionHotkey }}
              </n-tag>
              <n-button
                size="small"
                :type="recordingHotkeyTarget === 'newSession' ? 'warning' : 'default'"
                @click="startRecordingHotkey('newSession')"
              >
                {{ recordingHotkeyTarget === 'newSession' ? '请按下组合键…' : '修改快捷键' }}
              </n-button>
            </n-space>
          </div>

          <div class="general-setting-item">
            <div class="general-setting-text">
              <span class="general-setting-label">切换全屏的快捷键</span>
              <n-text
                depth="3"
                style="font-size: 12px;"
              >
                在应用窗口获得焦点时按下该快捷键，即可切换窗口全屏 / 还原。点击右侧按钮后按下新的按键即可修改，按 Esc 取消录制。
              </n-text>
            </div>
            <n-space
              align="center"
              :size="12"
            >
              <n-tag size="medium">
                {{ settings.fullscreenHotkey }}
              </n-tag>
              <n-button
                size="small"
                :type="recordingHotkeyTarget === 'fullscreen' ? 'warning' : 'default'"
                @click="startRecordingHotkey('fullscreen')"
              >
                {{ recordingHotkeyTarget === 'fullscreen' ? '请按下按键…' : '修改快捷键' }}
              </n-button>
            </n-space>
          </div>

          <div class="settings-group-title settings-group-title--danger">安全与数据</div>

          <div class="general-setting-item">
            <div class="general-setting-text">
              <span class="general-setting-label">允许抓取本机与内网地址</span>
              <n-text depth="3" style="font-size: 12px;">
                默认关闭，用于防止网页抓取被诱导访问本机或局域网服务。仅在你需要调试自己信任的开发服务时开启。
              </n-text>
            </div>
            <n-switch v-model:value="settings.allowLocalNetworkFetch" />
          </div>

          <div class="general-setting-item">
            <div class="general-setting-text">
              <span class="general-setting-label">清空数据库</span>
              <n-text
                depth="3"
                style="font-size: 12px;"
              >
                永久删除全部会话、聊天记录、MCP 服务器配置、Skill，操作不可撤销。知识库、协作团队、定时任务数据不受影响。建议清空前自行备份重要对话。
              </n-text>
            </div>
            <n-popconfirm
              positive-text="确认清空"
              negative-text="取消"
              @positive-click="handleClearDatabase"
            >
              <template #trigger>
                <n-button
                  size="small"
                  type="error"
                  :loading="clearingDatabase"
                >
                  清空数据库
                </n-button>
              </template>
              此操作将永久删除全部会话、聊天记录、MCP 服务器配置、Skill，且无法恢复，确定继续？
            </n-popconfirm>
          </div>
        </n-card>

        <!-- 关于卡片 -->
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
                <InformationCircleOutline />
              </n-icon>
              <span>关于</span>
            </div>
          </template>

          <!-- 关于内容 -->
          <div class="about-content">
            <div class="about-item">
              <span class="about-label">版本</span>
              <n-tag
                type="success"
                size="small"
              >
                v{{ currentAppVersion || "…" }}
              </n-tag>
            </div>
            <div class="about-item">
              <span class="about-label">许可证</span>
              <n-tag
                type="info"
                size="small"
              >
                MPL-2.0
              </n-tag>
            </div>
            <div class="about-item">
              <span class="about-label">GitHub</span>
              <n-text
                underline
                class="about-link"
              >
                baiyuheniao/BaiyuAISpace2
              </n-text>
            </div>
            
            <div
              class="about-item"
              style="margin-top: 16px;"
            >
              <n-space>
                <n-button
                  type="primary"
                  size="small"
                  :loading="checkingUpdate"
                  @click="checkLatestVersion"
                >
                  检测最新版本
                </n-button>
                <n-button
                  type="primary"
                  size="small"
                  @click="exportLogs"
                >
                  导出日志
                </n-button>
              </n-space>
            </div>
          </div>
        </n-card>
>>>>>>> 471d7af (fix: 修复设置页通用卡片设置项 div 未闭合导致的竖排错乱)

        <!-- 页脚 -->
        <div class="footer-text">
          <n-text
            depth="3"
            style="font-size: 12px;"
          >
            Made with ❤️ by Baiyu
          </n-text>
        </div>
      </div>
    </n-layout-content>

  </n-layout>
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

/* 设置卡片样式（卡片根元素在子组件里，用 :deep 透进去） */
.settings-container :deep(.settings-card) {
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

/* 卡片标题样式（各卡片子组件共用，用 :deep 透进去） */
.settings-container :deep(.card-header) {
  display: flex;
  align-items: center;
  gap: 10px;
  font-size: 16px;
  font-weight: 600;

  .n-button {
    margin-left: auto;
  }
}
</style>
