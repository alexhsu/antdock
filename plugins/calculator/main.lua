-- 计算器：在启动器里直接输入算式（2+3*4、(1+0.5)^10、2^0.5），输入框下面直接给出结果，
-- 回车把结果复制到剪贴板。
--
-- 只认数字、小数点和 + - * / % ^ ( )：出现别的字符就不是算式，这个插件不出声。
-- 故意不用 load("return " .. 输入) 去算：那样在启动器里打什么都等于在执行 Lua。

local M = {}

-- 输入拆成一串记号：数字，或者运算符。出现别的字符 → 不是算式。
-- 第二个返回值说明里面有没有运算符：光是一个数（年份、版本号）不算算式。
-- Lua 的模式串没有「或」，整数和小数开头（.5）分两回找
local function tokenize(text)
  local tokens, pos, has_operator = {}, 1, false
  while pos <= #text do
    local _, e, number = text:find("^%s*(%d+%.?%d*)", pos)
    if not e then _, e, number = text:find("^%s*(%.%d+)", pos) end
    if e then
      -- 一律按浮点算：Lua 的整数加减乘到头会绕回去，整数对零取余还会报错
      tokens[#tokens + 1] = tonumber(number) + 0.0
      pos = e + 1
    else
      local _, last, op = text:find("^%s*([%^%+%-*/%%%(%)])", pos)
      if not last then
        -- 后面既没有数字也没有运算符了：只剩空白就算读完，混着别的字符就不是算式
        if text:sub(pos):find("%S") then return nil end
        break
      end
      tokens[#tokens + 1] = op
      has_operator = true
      pos = last + 1
    end
  end
  if not has_operator then return nil end
  return tokens
end

-- 递归下降：expr → term → power → atom。^ 从右往左结合，正负号比乘方低（-2^2 = -4，和 Lua 一样）
local parse

local function atom(tokens, i)
  local t = tokens[i]
  if type(t) == "number" then return t, i + 1 end
  if t ~= "(" then return nil end
  local value, next = parse(tokens, i + 1)
  if value == nil or tokens[next] ~= ")" then return nil end
  return value, next + 1
end

local function power(tokens, i)
  local sign = tokens[i]
  if sign == "+" or sign == "-" then
    local value, next = power(tokens, i + 1)
    if value == nil then return nil end
    return sign == "-" and -value or value, next
  end
  local base, next = atom(tokens, i)
  if base == nil or tokens[next] ~= "^" then return base, next end
  local exponent, after = power(tokens, next + 1)
  if exponent == nil then return nil end
  return base ^ exponent, after
end

local function term(tokens, i)
  local value, next = power(tokens, i)
  while value ~= nil do
    local op = tokens[next]
    if op ~= "*" and op ~= "/" and op ~= "%" then break end
    local rhs, after = power(tokens, next + 1)
    if rhs == nil then return nil end
    value = op == "*" and value * rhs or op == "/" and value / rhs or value % rhs
    next = after
  end
  return value, next
end

parse = function(tokens, i)
  local value, next = term(tokens, i)
  while value ~= nil do
    local op = tokens[next]
    if op ~= "+" and op ~= "-" then break end
    local rhs, after = term(tokens, next + 1)
    if rhs == nil then return nil end
    value = op == "+" and value + rhs or value - rhs
    next = after
  end
  return value, next
end

-- 结果怎么写：整数值不带小数点，其余留 10 位有效数字；无穷和「不是数」（1/0、0/0）不给答案
local function show(value)
  if value ~= value or value == math.huge or value == -math.huge then return nil end
  if value == math.floor(value) and math.abs(value) < 1e15 then return string.format("%.0f", value) end
  return string.format("%.10g", value)
end

function M.query(text)
  local tokens = tokenize(text)
  if not tokens then return end
  local value, next = parse(tokens, 1)
  -- 没读完（2 3）或者没算出来（2+）都不是算式
  if value == nil or tokens[next] ~= nil then return end
  local shown = show(value)
  if shown then return { answer = { text = "= " .. shown, copy = shown } } end
end

return M
