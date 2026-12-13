-- 网页搜索：关键词插件。在启动器里输入「g 关键词」，几个搜索引擎各出一行，回车用默认浏览器
-- 打开那个引擎的搜索结果；只输入「g」则各搜索引擎打开自己的首页。
--
-- 想换搜索引擎就改下面这张表：search 里的 %s 会被换成编码过的关键词。

local engines = {
  { name = "DuckDuckGo", search = "https://duckduckgo.com/?q=%s", home = "https://duckduckgo.com/" },
  { name = "必应", search = "https://www.bing.com/search?q=%s", home = "https://www.bing.com/" },
  { name = "Google", search = "https://www.google.com/search?q=%s", home = "https://www.google.com/" },
}

-- 地址里只能放这些字符不动，其余的按字节写成 %XX（中文关键词就是这样变成一串 %E4%BD… 的）
local function encode(text)
  return (text:gsub("[^%w%-%._~]", function(byte) return string.format("%%%02X", byte:byte()) end))
end

local function query(text)
  local rows = {}
  for i, engine in ipairs(engines) do
    local url, title
    if text == "" then
      url, title = engine.home, "打开 " .. engine.name
    else
      url = engine.search:format(encode(text))
      title = engine.name .. " 搜索「" .. text .. "」"
    end
    -- 编码后的地址里不会有单引号，所以这样包进 sh 的单引号是安全的
    rows[i] = { id = tostring(i), title = title, subtitle = url, icon = { name = "web-browser" }, command = "xdg-open '" .. url .. "'" }
  end
  return rows
end

return { query = query }
