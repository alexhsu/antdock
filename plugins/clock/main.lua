-- 模拟时钟：表盘 + 刻度 + 时针 / 分针 / 秒针。
-- 画布尺寸在 antdock.width / antdock.height 里（width 是 plugin.toml 的 width，
-- height 是 dock 条内容区的高度），按它居中。
local M = {}

local ink = "#e8eaed"

-- 一根针：angle 从 12 点方向起顺时针（度），len 是针长，width 是针宽
local function hand(cx, cy, angle, len, width, color)
  local rad = math.rad(angle - 90) -- 0° 在屏幕坐标里朝右，减 90 让 0° 朝上
  return {
    k = "line",
    x1 = cx,
    y1 = cy,
    x2 = cx + math.cos(rad) * len,
    y2 = cy + math.sin(rad) * len,
    width = width,
    color = color,
  }
end

-- 一条刻度：贴着盘沿，从半径 r_from 到 r_to
local function tick(cx, cy, angle, r_from, r_to, color)
  local rad = math.rad(angle - 90)
  return {
    k = "line",
    x1 = cx + math.cos(rad) * r_from,
    y1 = cy + math.sin(rad) * r_from,
    x2 = cx + math.cos(rad) * r_to,
    y2 = cy + math.sin(rad) * r_to,
    width = 1,
    color = color,
  }
end

function M.draw()
  local t = os.date("*t")
  local w, h = antdock.width, antdock.height
  local cx, cy = w / 2, h / 2
  local r = math.min(w, h) / 2 - 4
  local accent = "#e5484d"

  local out = {
    -- 盘沿要细：粗了会和刻度、针糊在一起
    { k = "ring", x = cx, y = cy, r = r, width = 1.5, color = ink },
  }
  -- 12 条刻度，细线、贴着盘沿；12 / 3 / 6 / 9 点的略长、颜色实一点，其余半透明，
  -- 远看能认出象限，又不抢针的轮廓
  for i = 0, 11 do
    local major = i % 3 == 0
    out[#out + 1] = tick(cx, cy, i * 30, r - (major and 7 or 5), r - 2, major and ink or "#e8eaedaa")
  end
  -- 时针 / 分针 / 秒针：时针 30°/小时（带分钟的零头），分针 6°/分钟，秒针 6°/秒
  out[#out + 1] = hand(cx, cy, (t.hour % 12 + t.min / 60) * 30, r * 0.45, 2, ink)
  out[#out + 1] = hand(cx, cy, (t.min + t.sec / 60) * 6, r * 0.75, 1.5, ink)
  out[#out + 1] = hand(cx, cy, t.sec * 6, r * 0.85, 1, accent)
  out[#out + 1] = { k = "circle", x = cx, y = cy, r = 1.8, color = accent }
  return out
end

-- 点一下表盘：给个反应——打印一声（进 antdock.log）
function M.click(x, y)
  print(("时钟被点了 (%.0f, %.0f)"):format(x, y))
end

return M
