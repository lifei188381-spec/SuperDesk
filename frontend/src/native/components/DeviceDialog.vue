<script setup>
// 备注名、分组（别人的设备才有）、本机记住的访问密码（谁的设备都可能有：连接时勾了“记住密码”）
import { ref, computed, watch, nextTick } from 'vue';
import { NModal, NCard, NInput, NAutoComplete, NButton, NForm, NFormItem } from 'naive-ui';
import { st, invoke, refreshTunnels } from '../store';
import { askPass } from '../devices';
import { toast } from '@/common/theme';
import { fmtCode } from '@/common/fmt';

const show = computed({ get: () => !!st.dlg, set: (v) => { if (!v) st.dlg = null; } });
const d = computed(() => (st.dlg && st.dlg.dev) || {});
const remark = ref(''), tag = ref('');
const tagIn = ref(null);
watch(() => st.dlg, (v) => {
  if (!v) return;
  remark.value = v.dev.remark || ''; tag.value = v.dev.tag || '';
  nextTick(() => setTimeout(() => { tagIn.value && tagIn.value.focus(); }, 60));
});
const tagOpts = computed(() => ((st.dlg && st.dlg.tags) || []).filter((t) => !tag.value || t.includes(tag.value)).map((t) => ({ label: t, value: t })));
async function save() {
  const x = d.value, patch = { name: x.name, platform: x.platform, remark: remark.value.trim() || null };
  if (!x.mine) {
    patch.tag = tag.value.trim() || null;
    if (!x.last && !patch.tag) patch.last = Date.now();
  }
  await invoke('book_set', { id: x.id, patch });
  st.dlg = null; refreshTunnels();
}
// 记住的密码：清掉（下次连接重新问），或者现在换一个（先和对方核对）
async function forgetPass() { await invoke('pass_set', { device: d.value.id, pass: '' }); toast('已清除记住的密码，下次连接时重新输入'); refreshTunnels(); st.dlg = null; }
function changePass() { const x = d.value; st.dlg = null; askPass(x, () => toast('新密码已核对')); }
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
        </template>
        <n-form-item label="访问密码" :show-feedback="false" style="margin-top:10px">
          <div class="row" style="width:100%;align-items:center">
            <span class="grow muted">{{ d.pass ? '已记住（只存在这台电脑上）' : '没记住，连接时会问' }}</span>
            <n-button size="small" @click="changePass">{{ d.pass ? '换一个' : '现在输入' }}</n-button>
            <n-button v-if="d.pass" size="small" quaternary @click="forgetPass">清除</n-button>
          </div>
        </n-form-item>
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
