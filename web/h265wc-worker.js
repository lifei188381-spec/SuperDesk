// 编码帧变换的 worker（见 h265wc.js）：认出“H.264 外壳”里的 H.265，交回页面去解码；认不出的帧原样放行
importScripts('h265wc.js');
self.onrtctransform = function (e) {
  var t = e.transformer, writer = t.writable.getWriter();
  t.readable.pipeTo(new WritableStream({
    write: function (frame) {
      var r = self.SDWC.unwrap(new Uint8Array(frame.data));
      if (!r) return writer.write(frame);
      // 拷一份再转交（原数组是整帧的视图）
      var au = r.au.slice();
      self.postMessage({ key: r.key, h264: r.h264, c444: r.c444, seq: r.seq, au: au.buffer }, [au.buffer]);
    }
  })).catch(function () {});
};
