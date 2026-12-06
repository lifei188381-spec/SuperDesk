<script setup>
// 分组 / 访问密码（别人的设备才有分组和密码；同账号的设备只改备注名）
import { ref, computed, watch, nextTick } from 'vue';
import { NModal, NCard, NInput, NAutoComplete, NButton, NForm, NFormItem } from 'naive-ui';
import { st, invoke, refreshTunnels } from '../store';
import { fmtCode } from '@/common/fmt';

const show = computed({ get: () => !!st.dlg, set: (v) => { if (!v) st.dlg = null; } });
const d = computed(() => (st.dlg && st.dlg.dev) || {});
const remark = ref(''), tag = ref(''), pass = ref('');
const passIn = ref(null), tagIn = ref(null);
watch(() => st.dlg, (v) => {
  if (!v) return;
  remark.value = v.dev.remark || ''; tag.value = v.dev.tag || ''; pass.value = '';
  nextTick(() => setTimeout(() => { const t = v.tip ? passIn.value : tagIn.value; t && t.focus(); }, 60));
});
const tagOpts = computed(() => ((st.dlg && st.dlg.tags) || []).filter((t) => !tag.value || t.includes(tag.value)).map((t) => ({ label: t, value: t })));
async function save() {
  const x = d.value, patch = { name: x.name, platform: x.platform, remark: remark.value.trim() || null };
  if (!x.mine) {
    patch.tag = tag.value.trim() || null;
    if (pass.value.trim()) patch.pass = pass.value.trim();
    if (!x.last && !patch.tag) patch.last = Date.now();
  }
  await invoke('book_set', { id: x.id, patch });
  st.dlg = null; refreshTunnels();
}
async function remove() { await invoke('book_remove', { id: d.value.id }); st.dlg = null; refreshTunnels(); }
</script>

<template>
  <n-modal v-model:show="show">
    <n-card style="width:400px;max-width:92vw" :bordered="false" closable :title="d.remark || d.name" @close="show = false">
      <div class="muted mono" style="margin-top:-8px">{{ fmtCode(d.id) }}</div>
      <n-form @submit.prevent="save">
        <n-form-item label="备注名" :show-feedback="false" style="margin-top:10px">
          <n-input v-model:value="remark" :maxlength="40" placeholder="不填就显示设备自己的名字" @keydown.enter="save" />
        </n-form-item>
        <template v-if="!d.mine">
          <n-form-item label="分组" :show-feedback="false" style="margin-top:10px">
            <n-auto-complete ref="tagIn" v-model:value="tag" :options="tagOpts" :maxlength="20" placeholder="例如：公司、客户 A（留空表示不分组）" :get-show="() => true" @keydown.enter="save" />
          </n-form-item>
          <n-form-item label="访问密码（固定密码或当前验证码）" :show-feedback="false" style="margin-top:10px">
            <n-input ref="passIn" v-model:value="pass" :placeholder="d.pass ? '已经记住；要换就填新的' : ''" :input-props="{ autocomplete: 'off', spellcheck: false }" @keydown.enter="save" />
          </n-form-item>
        </template>
      </n-form>
      <div class="muted" style="margin-top:10px">{{ (st.dlg && st.dlg.tip) || (d.mine ? '' : '加了分组的设备会固定留在“我的设备”里，并且可以开端口隧道。') }}</div>
      <template #footer>
        <div class="row">
          <n-button type="primary" @click="save">保存</n-button>
          <n-button @click="show = false">取消</n-button>
          <span class="grow"></span>
          <n-button v-if="!d.mine" text type="error" @click="remove">从列表里移除</n-button>
        </div>
      </template>
    </n-card>
  </n-modal>
</template>
