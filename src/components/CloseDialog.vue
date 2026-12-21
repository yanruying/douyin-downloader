<script setup lang="ts">
// 关闭窗口确认对话框：
// - 空闲时：单选「最小化到系统托盘」或「直接退出程序」，并可选「记住我的选择」
// - 任务进行中时：提供三个明确动作按钮（取消 / 最小化到托盘继续任务 / 停止任务并退出）
//   不再出现「问你确定退出、勾最小化后点确定却不退出」的语义冲突。

import { ref, watch } from 'vue'

const props = defineProps<{
  modelValue: boolean
  busy: boolean
  downloading: boolean
}>()

const emit = defineEmits<{
  'update:modelValue': [v: boolean]
  action: [kind: 'tray' | 'quit', remember: boolean]
  cancel: []
}>()

const idleChoice = ref<'tray' | 'quit'>('quit')
const remember = ref(false)

watch(
  () => props.modelValue,
  (v) => {
    if (v) {
      idleChoice.value = 'quit'
      remember.value = false
    }
  },
)

function onIdleConfirm() {
  emit('action', idleChoice.value, remember.value)
  emit('update:modelValue', false)
}

function onBusyTray() {
  emit('action', 'tray', false)
  emit('update:modelValue', false)
}

function onBusyQuit() {
  emit('action', 'quit', false)
  emit('update:modelValue', false)
}

function onCancel() {
  emit('cancel')
  emit('update:modelValue', false)
}
</script>

<template>
  <el-dialog
    :model-value="modelValue"
    :title="busy ? (downloading ? '正在下载中' : '正在获取中') : '关闭程序'"
    width="430px"
    :close-on-click-modal="false"
    :close-on-press-escape="false"
    append-to-body
    @update:model-value="(v: boolean) => emit('update:modelValue', v)"
  >
    <template v-if="busy">
      <p class="text">
        当前正在{{ downloading ? '下载' : '获取' }}作品。你可以最小化到系统托盘继续在后台运行，或停止任务并退出程序。
      </p>
    </template>

    <template v-else>
      <p class="text">请选择关闭窗口后的操作：</p>
      <el-radio-group v-model="idleChoice" class="choice-group">
        <el-radio value="tray">最小化到系统托盘（保持后台运行）</el-radio>
        <el-radio value="quit">直接退出程序</el-radio>
      </el-radio-group>
      <el-checkbox v-model="remember" class="tray-check">
        记住我的选择，下次不再提示（可在「设置」中修改）
      </el-checkbox>
    </template>

    <template #footer>
      <template v-if="busy">
        <el-button @click="onCancel">取消</el-button>
        <el-button @click="onBusyTray">最小化到托盘</el-button>
        <el-button type="danger" @click="onBusyQuit">停止任务并退出</el-button>
      </template>
      <template v-else>
        <el-button @click="onCancel">取消</el-button>
        <el-button type="primary" @click="onIdleConfirm">确定</el-button>
      </template>
    </template>
  </el-dialog>
</template>

<style scoped>
.text {
  margin: 0 0 12px;
  line-height: 1.6;
  color: #303133;
}

.choice-group {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 8px;
  margin-bottom: 12px;
}

.tray-check {
  margin-top: 2px;
  color: #606266;
}
</style>
