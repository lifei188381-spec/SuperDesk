'use strict';
const { contextBridge, ipcRenderer } = require('electron');

contextBridge.exposeInMainWorld('sd', {
  getConfig: () => ipcRenderer.invoke('cfg:get'),
  saveConfig: (c) => ipcRenderer.invoke('cfg:set', c),
  resetIdentity: () => ipcRenderer.invoke('cfg:reset-identity'),
  displays: () => ipcRenderer.invoke('displays'),
  perms: () => ipcRenderer.invoke('perms'),
  askPerms: () => ipcRenderer.invoke('perms:ask'),
  setCapture: (c) => ipcRenderer.invoke('capture:set', c),
  clipGet: () => ipcRenderer.invoke('clip:get'),
  input: (displayId, m) => ipcRenderer.send('input', displayId, m),
  releaseInput: () => ipcRenderer.send('input:release'),
  sessionCount: (n) => ipcRenderer.send('session:count', n),
  setTab: (tab) => ipcRenderer.send('tab', tab),
  // 文件传输
  fsList: (dir) => ipcRenderer.invoke('fs:list', dir),
  putBegin: (id, dir, name) => ipcRenderer.invoke('fs:put-begin', id, dir, name),
  putChunk: (id, chunk) => ipcRenderer.send('fs:put-chunk', id, chunk),
  putEnd: (id) => ipcRenderer.invoke('fs:put-end', id),
  putAbort: (id) => ipcRenderer.invoke('fs:put-abort', id),
  fsOpen: (file) => ipcRenderer.invoke('fs:open', file),
  fsRead: (handle, len) => ipcRenderer.invoke('fs:read', handle, len),
  fsClose: (handle) => ipcRenderer.invoke('fs:close', handle),
});
