-- Inicialização headless do Path of Building PoE2 (equivalente ao HeadlessWrapper.lua, com
-- as funções do SimpleGraphic que faltam implementadas em Rust: tabela global __exc).
-- Roda com o diretório atual = <pob>/src.
arg = {}
dofile("_SimpleGraphic.def.lua")

function GetVirtualScreenSize() return 1920, 1080 end
GetTime = __exc.time
Inflate = __exc.inflate
Deflate = __exc.deflate
MakeDir = __exc.makedir
function GetScriptPath() return __exc.userdir end
function GetRuntimePath() return __exc.userdir end
function GetUserPath() return __exc.userdir end
function GetWorkDir() return "." end
function ConPrintf() end
function ConPrintTable() end

__callbackTable__ = {}
function runCallback(name, ...)
	if __callbackTable__[name] then
		return __callbackTable__[name](...)
	elseif __mainObject__ and __mainObject__[name] then
		return __mainObject__[name](__mainObject__, ...)
	end
end

package.path = "../runtime/lua/?.lua;../runtime/lua/?/init.lua;" .. package.path

-- lua-utf8 é módulo nativo; o PoB só o usa para formatar números e no EditControl (ASCII basta).
package.preload["lua-utf8"] = function()
	local u = {}
	for _, k in ipairs { "reverse", "gsub", "find", "sub", "match", "gmatch", "len", "lower", "upper", "rep", "byte", "format" } do
		u[k] = string[k]
	end
	u.char = string.char
	u.next = function(s, i, d) return (i or 0) + (d or 1) end
	return u
end

local l_require = require
function require(name)
	if name == "lcurl.safe" then return end -- rede: não é necessária
	return l_require(name)
end

do -- Launch.lua começa com "#@ SimpleGraphic"; o loadfile do LuaJIT embutido (Windows/CRLF) não pula essa linha
	local f = assert(io.open("Launch.lua", "rb"))
	local text = f:read("*a"):gsub("^#[^\n]*", "")
	f:close()
	assert(loadstring(text, "@Launch.lua"))()
end
launch.CheckForUpdate = function() end

runCallback("OnInit")
runCallback("OnFrame")
if __mainObject__.promptMsg then
	error("PoB falhou ao iniciar: " .. tostring(__mainObject__.promptMsg))
end
build = __mainObject__.main.modes["BUILD"]
