# 官网真机截图 / 录屏素材目录

官网在没有放置素材时会自动隐藏「实机画面」区块，不留任何空框，也不产生 404 请求。

当你准备好 Windows 11 真机截图（PNG/JPG/WebP）或短录屏（MP4/WebM）后，放入本目录并在同级 `manifest.json` 中登记即可：

```json
{
  "items": [
    {
      "label": "浅色桌面与 Dock",
      "src": "media/hero-light.png",
      "caption": "Windows 11 2560×1600 实机截图，开启顶栏歌词与液态玻璃 Dock。"
    },
    {
      "label": "黑曜石暗色",
      "src": "media/hero-dark.png",
      "caption": "暗色壁纸下的黑曜石烟熏玻璃主题。"
    }
  ]
}
```

支持图片和 `.mp4` / `.webm` 视频（视频会自动静音循环播放）。
