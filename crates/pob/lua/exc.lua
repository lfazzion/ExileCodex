-- Funções auxiliares sobre o PoB já inicializado. Tudo em `exc.*`; chamadas a partir do Rust.
exc = {}

local function recalc()
	build.buildFlag = true
	runCallback("OnFrame")
end
exc.recalc = recalc

local function refresh_build()
	build = __mainObject__.main.modes["BUILD"]
end

-- Build novo e vazio, nível `level`, classe/ascendência pelo nome em inglês ("Witch", "Infernalist").
function exc.new(class, ascend, level)
	if GlobalCache and GlobalCache.cachedData then wipeGlobalCache() end
	exc.opt = {}
	__mainObject__.main:SetMode("BUILD", false, "exc")
	runCallback("OnFrame")
	refresh_build()
	if class and class ~= "" then
		local spec = build.spec
		local cid
		for id, c in pairs(spec.tree.classes) do
			if c.name == class then cid = id end
		end
		if not cid then error("classe desconhecida: " .. class) end
		local aid = 0
		if ascend and ascend ~= "" then
			aid = nil
			for id, a in pairs(spec.tree.classes[cid].classes or {}) do
				if a.name == ascend then aid = id end
			end
			if not aid then error("ascendência desconhecida: " .. ascend) end
		end
		spec:SelectClass(cid)
		spec:SelectAscendClass(aid)
		spec:AddUndoState()
		build.characterLevelAutoMode = false
		build.characterLevel = level or 1
		-- Gemas sem nível informado: o maior que o personagem já pode usar (o padrão do PoB seria 20).
		build.skillsTab.defaultGemLevel = "characterLevel"
		build.configTab:BuildModList()
	end
	recalc()
end

function exc.load_xml(xml, name)
	if GlobalCache and GlobalCache.cachedData then wipeGlobalCache() end
	__mainObject__.main:SetMode("BUILD", false, name or "", xml)
	runCallback("OnFrame")
	refresh_build()
	if not build.calcsTab or not build.calcsTab.mainOutput then
		error("a build não carregou (XML inválido ou versão incompatível)")
	end
	recalc()
end

function exc.export_xml()
	return build:SaveDB("exc")
end

-- Todas as saídas numéricas do cálculo principal (centenas), chaves = nomes internos do PoB.
function exc.stats()
	local out = build.calcsTab.mainOutput
	local r = {}
	for k, v in pairs(out) do
		if type(v) == "number" and v == v and v ~= math.huge and v ~= -math.huge then
			r[k] = v
		end
	end
	-- Tabelas aninhadas relevantes (arma): MainHand.Accuracy etc.
	return r
end

-- Estatísticas da barra lateral do PoB, na ordem e com os rótulos dela: {stat, label, value}.
function exc.display()
	local actor = build.calcsTab.mainEnv.player
	local flags = actor.mainSkill.activeEffect.statSet.skillFlags
	local r = {}
	for _, d in ipairs(build.displayStats) do
		if d.stat and d.label and (not d.flag or flags[d.flag]) and d.stat ~= "SkillDPS" then
			local v = actor.output[d.stat]
			if v and d.childStat and type(v) == "table" then v = v[d.childStat] end
			if type(v) == "number" and ((d.condFunc and d.condFunc(v, actor.output)) or (not d.condFunc and v ~= 0)) then
				r[#r + 1] = { d.stat .. (d.childStat or ""), d.label, v }
			end
		end
	end
	return r
end

function exc.info()
	local spec = build.spec
	local grp = build.skillsTab.socketGroupList[build.mainSocketGroup]
	local main = grp and grp.displaySkillList and grp.displaySkillList[grp.mainActiveSkill]
	local skill = main and main.activeEffect and main.activeEffect.grantedEffect and main.activeEffect.grantedEffect.name or ""
	return {
		class = spec.curClassName or "", ascend = spec.curAscendClassName or "",
		level = build.characterLevel, tree = spec.treeVersion or "",
		points = spec:CountAllocNodes(), skill = skill, group = build.mainSocketGroup or 0,
	}
end

local function node_by_id(id)
	local n = build.spec.nodes[id]
	if not n then error("nó " .. tostring(id) .. " não existe na árvore") end
	return n
end

-- Aloca nós (com o caminho mais curto até a árvore já alocada). Devolve quantos nós ficaram a mais.
function exc.alloc(ids)
	local spec = build.spec
	local before = spec:CountAllocNodes()
	for _, id in ipairs(ids) do
		local n = node_by_id(id)
		if not n.alloc then
			if not n.path then error("nó " .. id .. " não é alcançável a partir da árvore atual") end
			spec:AllocNode(n)
		end
	end
	spec:AddUndoState()
	recalc()
	return spec:CountAllocNodes() - before
end

function exc.dealloc(ids)
	local spec = build.spec
	local before = spec:CountAllocNodes()
	for _, id in ipairs(ids) do
		local n = node_by_id(id)
		if n.alloc then spec:DeallocNode(n) end
	end
	spec:AddUndoState()
	recalc()
	return before - spec:CountAllocNodes()
end

function exc.alloc_list()
	local t = {}
	for id in pairs(build.spec.allocNodes) do t[#t + 1] = id end
	table.sort(t)
	return t
end

-- Busca nós por nome ou texto de stat (case-insensitive, todos os termos). Devolve até `limit`.
function exc.tree_search(query, limit)
	local terms = {}
	for w in query:lower():gmatch("%S+") do terms[#terms + 1] = w end
	local res = {}
	for id, n in pairs(build.spec.tree.nodes) do
		local name = n.dn or n.name or ""
		if name ~= "" and not n.isProxy and n.type ~= "ClassStart" then
			local text = name:lower()
			if n.sd then text = text .. " " .. table.concat(n.sd, " "):lower() end
			local ok = true
			for _, t in ipairs(terms) do
				if not text:find(t, 1, true) then ok = false break end
			end
			if ok then
				local live = build.spec.nodes[id] or n
				res[#res + 1] = {
					id = id, name = name, type = n.type or "", asc = n.ascendancyName or "",
					stats = table.concat(n.sd or {}, "; "), alloc = live.alloc and true or false,
					dist = live.pathDist or (live.path and #live.path) or -1,
				}
			end
		end
	end
	table.sort(res, function(a, b)
		-- exatos no nome primeiro, depois menor distância
		local ea, eb = a.name:lower() == query:lower(), b.name:lower() == query:lower()
		if ea ~= eb then return ea end
		if a.dist ~= b.dist then
			if a.dist < 0 then return false end
			if b.dist < 0 then return true end
			return a.dist < b.dist
		end
		return a.id < b.id
	end)
	local out = {}
	for i = 1, math.min(limit or 20, #res) do out[i] = res[i] end
	return out
end

-- Equipa um item (texto no formato do PoB / Ctrl+C do jogo em inglês) no slot.
function exc.equip(slot, text)
	local it = build.itemsTab
	local s = it.slots[slot]
	if not s then
		local names = {}
		for _, sl in ipairs(it.orderedSlots) do names[#names + 1] = sl.slotName end
		error("slot desconhecido '" .. slot .. "'. Slots: " .. table.concat(names, ", "))
	end
	local item = new("Item"):Item(text)
	if not item.base then error("não consegui interpretar o item (base desconhecida; use texto em inglês)") end
	it:AddItem(item, true)
	s:SetSelItemId(item.id)
	it:PopulateSlots()
	it:AddUndoState()
	recalc()
	return item.name or ""
end

function exc.unequip(slot)
	local s = build.itemsTab.slots[slot]
	if not s then error("slot desconhecido '" .. slot .. "'") end
	s:SetSelItemId(0)
	build.itemsTab:PopulateSlots()
	build.itemsTab:AddUndoState()
	recalc()
end

-- Lista os grupos de gemas e as habilidades ativas de cada um.
function exc.skills()
	local r = {}
	for gi, g in ipairs(build.skillsTab.socketGroupList) do
		local gems = {}
		for _, gem in ipairs(g.gemList) do
			gems[#gems + 1] = (gem.nameSpec or "?") .. (gem.enabled and "" or "(off)")
		end
		local act = {}
		for si, s in ipairs(g.displaySkillList or {}) do
			act[#act + 1] = s.activeEffect and s.activeEffect.grantedEffect and s.activeEffect.grantedEffect.name or "?"
		end
		r[#r + 1] = { index = gi, label = g.label or "", gems = table.concat(gems, ", "), active = table.concat(act, " | "), enabled = g.enabled and true or false }
	end
	return r
end

function exc.set_main_skill(group, skill)
	local groups = build.skillsTab.socketGroupList
	if not groups[group] then error("grupo " .. tostring(group) .. " não existe (" .. #groups .. " grupos)") end
	build.mainSocketGroup = group
	if skill then
		local g = groups[group]
		if not g.displaySkillList or not g.displaySkillList[skill] then error("habilidade " .. skill .. " não existe no grupo") end
		g.mainActiveSkill = skill
	end
	recalc()
end

-- Novo grupo de gemas (ativa + suportes pelo nome em inglês); vira o principal. Devolve o índice do grupo.
function exc.add_skill(names, level)
	local st = build.skillsTab
	local group = { label = "", enabled = true, includeInFullDPS = true, gemList = {}, mainActiveSkill = 1, mainActiveSkillCalcs = 1 }
	for _, name in ipairs(names) do
		group.gemList[#group.gemList + 1] = {
			nameSpec = name, level = level, quality = 0, enabled = true, enableGlobal1 = true, enableGlobal2 = false, count = 1,
			statSet = {}, statSetCalcs = {}, skillMinionSkillStatSetIndexLookup = {}, skillMinionSkillStatSetIndexLookupCalcs = {}, new = level == nil,
		}
	end
	st:ProcessSocketGroup(group)
	for _, g in ipairs(group.gemList) do
		if g.errMsg or not g.gemData then error("gema desconhecida: " .. tostring(g.nameSpec) .. " (use o nome em inglês)") end
	end
	if level == nil then
		-- O PoB preenche o nível vazio com o máximo da gema, mesmo em personagem de nível baixo.
		for _, g in ipairs(group.gemList) do g.level = st:ProcessGemLevel(g.gemData) end
		st:ProcessSocketGroup(group)
	end
	table.insert(st.socketGroupList, group)
	st:UpdateGlobalGemCountAssignments()
	build.mainSocketGroup = #st.socketGroupList
	recalc()
	return #st.socketGroupList
end

function exc.remove_skill(group)
	local st = build.skillsTab
	if not st.socketGroupList[group] then error("grupo " .. group .. " não existe") end
	table.remove(st.socketGroupList, group)
	st:UpdateGlobalGemCountAssignments()
	if build.mainSocketGroup > #st.socketGroupList then build.mainSocketGroup = math.max(#st.socketGroupList, 1) end
	recalc()
end

-- Para cada nó candidato: aloca (com o caminho), lê as estatísticas `keys`, desfaz. Estado final = inicial.
function exc.rank(ids, keys)
	local spec = build.spec
	local res = {}
	local n0 = spec:CountAllocNodes()
	for _, id in ipairs(ids) do
		local n = spec.nodes[id]
		if n and not n.alloc and n.path then
			local before = {}
			for k in pairs(spec.allocNodes) do before[k] = true end
			spec:AllocNode(n)
			local added = {}
			for k in pairs(spec.allocNodes) do if not before[k] then added[#added + 1] = k end end
			recalc()
			local out = build.calcsTab.mainOutput
			local st = {}
			for _, k in ipairs(keys) do st[k] = type(out[k]) == "number" and out[k] or 0 end
			res[#res + 1] = { id = id, cost = #added, stats = st }
			for _, k in ipairs(added) do
				local an = spec.nodes[k]
				if an and an.alloc then spec:DeallocNode(an) end
			end
			if spec:CountAllocNodes() ~= n0 then error("não consegui desfazer a alocação do nó " .. id) end
		end
	end
	recalc()
	return res
end

-- Guarda e restaura builds carregadas (campos do objeto `build`, que o PoB reinicia a cada carga).
-- Serve ao daemon: alternar entre builds já calculadas sem recarregar.
exc.stash = {}

function exc.stash_save(key)
	local t = {}
	for k, v in pairs(build) do t[k] = v end
	exc.stash[key] = t
end

function exc.stash_restore(key)
	local t = exc.stash[key]
	if not t then return false end
	if GlobalCache and GlobalCache.cachedData then wipeGlobalCache() end
	for k in pairs(build) do build[k] = nil end
	for k, v in pairs(t) do build[k] = v end
	exc.stash[key] = nil
	return true
end

function exc.stash_drop(key)
	exc.stash[key] = nil
end

-- ---------------------------------------------------------------------------------------------
-- Benchmark determinístico: mesma configuração para toda build (ver crates/pob/src/bench.rs).
--
-- A aba Configuration da build é DESCARTADA: o conjunto de configuração ativo é recriado com os
-- padrões do PoB (CreateConfigSet) e só então se aplica o perfil. Assim "inimigo chocado",
-- "sempre com vida cheia", cargas, buffs e modificadores personalizados definidos pelo jogador
-- não entram no número. O que sobra de config é padrão do PoB (cargas/frenzy/power/endurance
-- desligadas, penalidade de resistência de Endgame -60%) mais o que o perfil abaixo fixa.
-- Itens, árvore e gemas da build ficam como estão (são a build).

-- Estatísticas lidas de mainOutput (nomes internos do PoB). Ausente = não existe nesta build.
local BENCH_KEYS = {
	"CombinedDPS", "TotalDPS", "TotalDot", "TotalDotDPS", "FullDPS", "FullDotDPS", "AverageDamage", "Speed", "HitSpeed",
	"CritChance", "HitChance", "IgniteDPS", "BleedDPS", "PoisonDPS", "ImpaleDPS", "DecayDPS",
	"Life", "LifeUnreserved", "EnergyShield", "Mana", "ManaUnreserved", "Spirit", "SpiritUnreserved", "Ward",
	"TotalEHP", "PhysicalMaximumHitTaken", "FireMaximumHitTaken", "ColdMaximumHitTaken", "LightningMaximumHitTaken",
	"ChaosMaximumHitTaken", "SecondMinimalMaximumHitTaken", "TotalNumberOfHits",
	"FireResist", "ColdResist", "LightningResist", "ChaosResist",
	"FireResistOverCap", "ColdResistOverCap", "LightningResistOverCap", "ChaosResistOverCap",
	"MissingFireResist", "MissingColdResist", "MissingLightningResist", "MissingChaosResist",
	"PhysicalDamageReductionMax", "Armour", "Evasion", "EvadeChance", "MeleeEvadeChance", "BlockChance", "SpellBlockChance",
	"BlockChanceMax", "EffectiveMovementSpeedMod", "MovementSpeedMod",
	"PowerChargesMax", "FrenzyChargesMax", "EnduranceChargesMax",
}

local function norm_empty(v)
	if v == nil or v == false or v == 0 or v == "" then return nil end
	return v
end

-- Recria o conjunto de configuração ativo com os padrões do PoB e devolve o antigo.
local function reset_config()
	local ct = build.configTab
	local id = ct.activeConfigSetId
	local old = ct.configSets[id]
	ct:CreateConfigSet(id, old.title)
	return old, ct.configSets[id]
end

-- O que o jogador mudou na configuração (antes do descarte), em linhas "chave=valor" ordenadas.
local function config_overrides(old, fresh)
	local seen, out = {}, {}
	local function add(k)
		if seen[k] then return end
		seen[k] = true
		local ov, dv = norm_empty(old.input[k]), norm_empty(fresh.input[k])
		if ov ~= dv and k ~= "customMods" then
			out[#out + 1] = k .. "=" .. tostring(old.input[k])
		end
	end
	for k in pairs(old.input) do add(k) end
	for k in pairs(fresh.input) do add(k) end
	table.sort(out)
	local mods = 0
	for _, b in ipairs(old.customModsList or {}) do
		if b.enabled ~= false and b.text and b.text:match("%S") then
			for line in b.text:gmatch("[^\n]+") do
				if line:match("%S") then mods = mods + 1 end
			end
		end
	end
	if mods > 0 then out[#out + 1] = "modificadores_personalizados=" .. mods .. " linha(s)" end
	return out
end

-- Itens de mod que o PoB não entende (equipados) e nós da árvore alocados com texto não suportado.
local function unsupported_report()
	local items, nodes, names = 0, 0, {}
	local it = build.itemsTab
	for slotName, slot in pairs(it.slots) do
		if type(slotName) == "string" and not slotName:find("Swap") and slot.selItemId and slot.selItemId > 0 then
			local item = it.items[slot.selItemId]
			if item then
				for _, listName in ipairs { "implicitModLines", "explicitModLines", "enchantModLines", "runeModLines", "buffModLines" } do
					for _, ml in ipairs(item[listName] or {}) do
						if ml.extra and (not item.CheckModLineVariant or item:CheckModLineVariant(ml)) then
							items = items + 1
							if #names < 6 then names[#names + 1] = (ml.line or "?") end
						end
					end
				end
			end
		end
	end
	for id, node in pairs(build.spec.allocNodes) do
		if node.type ~= "ClassStart" and (node.unknown or node.extra) then
			nodes = nodes + 1
			if #names < 6 then names[#names + 1] = (node.dn or node.name or tostring(id)) end
		end
	end
	table.sort(names)
	return items, nodes, names
end

-- Flags da habilidade principal: na 1.0 ficam no conjunto de stats ativo (activeEffect.statSet).
local function skill_flags(ms)
	if not ms then return {} end
	return ms.skillFlags or (ms.activeEffect and ms.activeEffect.statSet and ms.activeEffect.statSet.skillFlags) or {}
end

-- Avisos sobre o que o PoB não simula por inteiro (dependem só da build, não do perfil).
local function skill_warnings()
	local w = {}
	local env = build.calcsTab.mainEnv
	local ms = env.player.mainSkill
	local flags = skill_flags(ms)
	if not ms or not ms.activeEffect then
		w[#w + 1] = "sem habilidade principal ativa"
		return w
	end
	if ms.minion or flags.minion then w[#w + 1] = "minions: tempo ativo, IA e posicionamento não simulados (PoB assume 100%)" end
	if flags.totem then w[#w + 1] = "totem: dano depende de limite de totens e tempo de colocação" end
	if flags.trap or flags.mine then w[#w + 1] = "armadilha/mina: dano depende de colocação e detonação" end
	if flags.brand then w[#w + 1] = "marca: depende de anexar e ativar" end
	if ms.triggeredBy or (ms.skillData and ms.skillData.triggered) then
		w[#w + 1] = "habilidade disparada (trigger): taxa depende da fonte"
	end
	local nfull = 0
	for _, g in ipairs(build.skillsTab.socketGroupList) do
		if g.enabled and g.includeInFullDPS then nfull = nfull + 1 end
	end
	if nfull > 1 then w[#w + 1] = "Full DPS soma " .. nfull .. " grupos de habilidade (rotação assumida pelo jogador)" end
	local unk = 0
	for _, g in ipairs(build.skillsTab.socketGroupList) do
		for _, gem in ipairs(g.gemList or {}) do
			if g.enabled and gem.enabled and (gem.errMsg or not gem.gemData) then unk = unk + 1 end
		end
	end
	if unk > 0 then w[#w + 1] = unk .. " gema(s) desconhecida(s) pelo PoB" end
	return w
end

-- Entradas do índice de clear (fórmula em bench.rs). Chaves "Clear_*": geometria da habilidade principal
-- (área, projéteis, perfuração, encadeamento), proliferação, habilidade de movimento e vida dos monstros
-- no nível do inimigo do perfil (tabela do próprio PoB: Data/Misc.lua monsterLifeTable x mapLevelLifeMult).
local function num_or_nil(v)
	if type(v) == "number" and v == v and v ~= math.huge and v ~= -math.huge then return v end
end

local function clear_collect(env, out, st)
	local ms = env.player.mainSkill
	local flags = skill_flags(ms)
	for _, k in ipairs { "AreaOfEffectRadius", "ProjectileCount", "PierceCount", "ChainMax", "ForkCountMax", "SplitCount" } do
		st["Clear_" .. k] = num_or_nil(out[k])
	end
	-- Área: o PoB só calcula o raio do conjunto de stats ativo (ex. Fireball ativo = projétil, a explosão
	-- fica no conjunto 2). Sem raio na saída, usa o maior raio base entre os conjuntos da gema, escalado pelo
	-- modificador de área da build (raio x sqrt(área)); sem raio nenhum nos dados, Clear_radius_default = 1.
	local ae = ms and ms.activeEffect
	local area = flags.area and true or false
	local baseRadius = 0
	for _, ss in ipairs(ae and ae.grantedEffect and ae.grantedEffect.statSets or {}) do
		if ss.baseFlags and ss.baseFlags.area then area = true end
		for _, cs in ipairs(ss.constantStats or {}) do
			if cs[1] == "active_skill_base_area_of_effect_radius" and (tonumber(cs[2]) or 0) > baseRadius then baseRadius = tonumber(cs[2]) end
		end
	end
	if area and not st.Clear_AreaOfEffectRadius and ms then
		if baseRadius > 0 then
			local inc, more = calcLib.mods(ms.skillModList, ms.skillCfg, "AreaOfEffect", "AreaOfEffectPrimary")
			local mod = math.max((1 + inc / 100) * more, 0)
			st.Clear_AreaOfEffectRadius = baseRadius * math.sqrt(mod)
		else
			st.Clear_radius_default = 1
		end
	end
	st.Clear_area = area and 1 or 0
	st.Clear_projectile = flags.projectile and 1 or 0
	st.Clear_melee = flags.melee and 1 or 0
	st.Clear_spell = flags.spell and 1 or 0
	st.Clear_minion = (flags.minion or (ms and ms.minion)) and 1 or 0
	-- Explosão ao matar (ExplodeMod): soma das chances, limitada a 100.
	local explode = 0
	for _, m in ipairs(env.player.modDB:List(nil, "ExplodeMod") or {}) do
		explode = explode + (tonumber(m.value) or tonumber(m.chance) or 0)
	end
	st.Clear_explode = math.min(explode, 100)
	-- Habilidade de movimento (Travel/Blink) em algum grupo ligado.
	local mover = 0
	for _, g in ipairs(build.skillsTab.socketGroupList) do
		if g.enabled then
			for _, s in ipairs(g.displaySkillList or {}) do
				local t = s.skillTypes or {}
				if t[SkillType.Travel] or t[SkillType.Blink] then mover = 1 end
			end
		end
	end
	st.Clear_movement_skill = mover
	local lvl = env.enemyLevel or 1
	st.Clear_enemy_level = lvl
	st.Clear_monster_life = (data.monsterLifeTable[lvl] or 0) * (data.mapLevelLifeMult[lvl] or 1)
end

local function bench_collect()
	local env = build.calcsTab.mainEnv
	local out = build.calcsTab.mainOutput
	local st = {}
	for _, k in ipairs(BENCH_KEYS) do
		local v = out[k]
		if type(v) == "number" and v == v and v ~= math.huge and v ~= -math.huge then st[k] = v end
	end
	-- Habilidade de minion: o dano está no minion, não no jogador.
	local mo = env.minion and env.minion.output
	if mo then
		for _, k in ipairs { "CombinedDPS", "TotalDPS", "TotalDot", "Life", "EnergyShield", "Speed", "AverageDamage" } do
			local v = mo[k]
			if type(v) == "number" and v == v and v ~= math.huge and v ~= -math.huge then st["Minion_" .. k] = v end
		end
	end
	clear_collect(env, out, st)
	return st
end

-- profiles: lista de { name, input } (definida em bench.rs; `input` = variáveis de ConfigOptions.lua).
-- Devolve { info, overrides, unsupported_items, unsupported_nodes, unsupported_names, warnings,
-- profiles = { [nome] = stats } }. A build fica no estado do último perfil (descartar depois).
function exc.bench(profiles)
	local out = { profiles = {} }
	local old, fresh = reset_config()
	out.overrides = config_overrides(old, fresh)
	for i, p in ipairs(profiles) do
		if i > 1 then reset_config() end
		local ct = build.configTab
		local cs = ct.configSets[ct.activeConfigSetId]
		for k, v in pairs(p.input) do cs.input[k] = v end
		ct:SetActiveConfigSet(ct.activeConfigSetId, false, true)
		recalc()
		if i == 1 then
			out.info = exc.info()
			local ui, un, names = unsupported_report()
			out.unsupported_items, out.unsupported_nodes, out.unsupported_names = ui, un, names
			out.warnings = skill_warnings()
		end
		out.profiles[p.name] = bench_collect()
	end
	return out
end

-- ---------------------------------------------------------------------------------------------
-- Otimizador (protótipo; laço e critérios em crates/pob/src/optimize.rs). Aqui só primitivas:
-- aplicar perfil, equipar o equipamento-modelo, listar e medir suportes e nós da árvore.
-- As medições usam a calculadora rápida do PoB (calcs.getMiscCalculator, a mesma do "node power"
-- e da ordenação de gemas por DPS): um cálculo por candidato, sem refazer a build inteira.

-- Aplica um perfil de inimigo (mesmo formato do bench) sobre a configuração padrão do PoB.
function exc.apply_profile(p)
	reset_config()
	local ct = build.configTab
	local cs = ct.configSets[ct.activeConfigSetId]
	for k, v in pairs(p.input or {}) do cs.input[k] = v end
	ct:SetActiveConfigSet(ct.activeConfigSetId, false, true)
	recalc()
end

local function main_group()
	return build.skillsTab.socketGroupList[build.mainSocketGroup]
end

local function main_active()
	local g = main_group()
	return g and g.displaySkillList and g.displaySkillList[g.mainActiveSkill or 1]
end

-- Estado do otimizador (zerado em exc.new): nós iniciais, calculadora, itens do equipamento-modelo, clear.
exc.opt = {}

-- Entradas que o índice de clear lê de cada saída (ver bench.rs).
local CLEAR_OUT = { "AverageDamage", "Speed", "TotalDot", "IgniteDPS", "BleedDPS", "PoisonDPS", "CombinedDPS", "TotalDPS", "EffectiveMovementSpeedMod" }
local CLEAR_GEO = { "AreaOfEffectRadius", "ProjectileCount", "PierceCount", "ChainMax", "ForkCountMax", "SplitCount" }

-- Parte do clear que vem da build calculada (flags da habilidade, raio base, vida dos monstros).
-- Depois dela, cada candidato só troca os números da saída. Só com o objetivo que usa clear.
function exc.opt_clear_base()
	local env = build.calcsTab.mainEnv
	local out = build.calcsTab.mainOutput
	local st = {}
	clear_collect(env, out, st)
	exc.opt.clear = { st = st, aoe = num_or_nil(out.AreaOfEffectMod) }
end

local function opt_clear(o)
	local base = exc.opt.clear
	if not base then return nil end
	local st = {}
	for k, v in pairs(base.st) do st[k] = v end
	for _, k in ipairs(CLEAR_OUT) do st[k] = num_or_nil(o[k]) end
	for _, k in ipairs(CLEAR_GEO) do
		local v = num_or_nil(o[k])
		if v then st["Clear_" .. k] = v end
	end
	-- Raio que o PoB não calcula (estimado no clear_collect): acompanha o modificador de área do candidato.
	local aoe = num_or_nil(o.AreaOfEffectMod)
	if not num_or_nil(o.AreaOfEffectRadius) and base.st.Clear_AreaOfEffectRadius and aoe and base.aoe and base.aoe > 0 then
		st.Clear_AreaOfEffectRadius = base.st.Clear_AreaOfEffectRadius * math.sqrt(aoe / base.aoe)
	end
	if o.Minion then
		for _, k in ipairs { "CombinedDPS", "TotalDPS", "TotalDot", "Speed", "AverageDamage" } do st["Minion_" .. k] = num_or_nil(o.Minion[k]) end
	end
	return st
end

-- Números que o otimizador lê de uma saída de cálculo.
local function opt_stats(o)
	local function g(k) return num_or_nil(o[k]) or 0 end
	local mh
	for _, k in ipairs { "PhysicalMaximumHitTaken", "FireMaximumHitTaken", "ColdMaximumHitTaken", "LightningMaximumHitTaken", "ChaosMaximumHitTaken" } do
		local v = num_or_nil(o[k])
		if v and v > 0 and (not mh or v < mh) then mh = v end
	end
	-- Sem FullDPS: a calculadora rápida só o calcula na base, o que falsearia o ganho dos candidatos.
	local dps = math.max(g("CombinedDPS"), g("TotalDPS"))
	if dps <= 0 and o.Minion then dps = math.max(num_or_nil(o.Minion.CombinedDPS) or 0, num_or_nil(o.Minion.TotalDPS) or 0) end
	local mov = num_or_nil(o.EffectiveMovementSpeedMod)
	return { dps = dps, ehp = g("TotalEHP"), life = g("Life"), es = g("EnergyShield"), maxhit = mh or 0,
		move = mov and (mov - 1) * 100 or 0, clear = opt_clear(o) }
end

-- Números da build atual (cálculo completo), no mesmo formato das medições rápidas.
function exc.opt_snapshot()
	return opt_stats(build.calcsTab.mainOutput)
end

-- Base de item: maior nível exigido <= maxlvl, do tipo pedido; `tag` (ex. int_armour) e `sub` (ex. Warstaff)
-- filtram quando existem. Empate: nome. Determinístico.
local function pick_base(itype, maxlvl, tag, sub)
	local best
	for id, b in pairs(data.itemBases) do
		if b.type == itype and not id:find("Unique") and not b.hidden and (b.req and (b.req.level or 1) or 1) <= maxlvl
			and (not tag or (b.tags and b.tags[tag])) and (sub == nil or b.subType == sub) and (sub ~= nil or b.subType == nil or itype ~= "Staff")
			and not (b.tags and b.tags.not_for_sale) then
			local lv = b.req and b.req.level or 1
			if not best or lv > best.lv or (lv == best.lv and b.name < best.name) then best = { lv = lv, name = b.name } end
		end
	end
	if not best and tag then return pick_base(itype, maxlvl, nil, sub) end
	return best and best.name
end

local CLASS_ARMOUR = {
	Witch = "int_armour", Sorceress = "int_armour", Monk = "dex_int_armour", Ranger = "dex_armour",
	Huntress = "str_dex_armour", Warrior = "str_armour", Mercenary = "str_dex_armour", Druid = "str_int_armour",
}

local DMG_ELEMENTS = { "Fire", "Cold", "Lightning" }

-- Equipamento-modelo "barato" (v1): bases do nível do personagem e mods T2–T3 realistas.
-- Resistências elementais fecham 75% com a penalidade de -60% (135/140/140 no total).
-- O dano vem da arma e de poucos mods compatíveis com as tags da habilidade principal.
-- `extra` = { for, des, int }: atributo que os nós não cobriram, em mods de até 33 (um por peça).
-- Devolve { slot = nome da base } do que foi equipado.
function exc.budget_gear(extra)
	for _, id in ipairs(exc.opt.gear_ids or {}) do
		local old = build.itemsTab.items[id]
		if old then build.itemsTab:DeleteItem(old, true) end
	end
	exc.opt.gear_ids = {}
	local act = main_active()
	if not act then error("sem habilidade principal") end
	local types = act.skillTypes or {}
	local ge = act.activeEffect.grantedEffect
	local lvl = math.min(build.characterLevel or 1, 80)
	local tag = CLASS_ARMOUR[build.spec.curClassName or ""]
	local isAttack = types[SkillType.Attack] and true or false
	local isSpell = types[SkillType.Spell] and not isAttack
	local isMinion = (types[SkillType.CreatesMinion] or act.minion) and true or false
	local element
	for _, e in ipairs(DMG_ELEMENTS) do
		if types[SkillType[e]] then element = element or e end
	end
	-- Atributo que falta, distribuído uma peça por vez.
	local attr_mods = {}
	local attr_slots = { "Amulet", "Ring 1", "Ring 2", "Belt", "Gloves", "Boots", "Helmet", "Body Armour" }
	local si = 1
	for i, name in ipairs { "Strength", "Dexterity", "Intelligence" } do
		local left = math.ceil(extra and extra[i] or 0)
		while left > 0 and si <= #attr_slots do
			local v = math.min(left, 33)
			attr_mods[attr_slots[si]] = "+" .. v .. " to " .. name
			left = left - v
			si = si + 1
		end
	end
	local items = {}
	local function add(slot, itype, mods, sub)
		if attr_mods[slot] then mods[#mods + 1] = attr_mods[slot] end
		local base = pick_base(itype, lvl, (itype ~= "Ring" and itype ~= "Amulet" and itype ~= "Belt") and tag or nil, sub)
		if not base then return end
		local text = "Rarity: RARE\nModelo " .. slot .. "\n" .. base .. "\nItem Level: 82\nQuality: 0\nImplicits: 0\n" .. table.concat(mods, "\n")
		items[#items + 1] = { slot = slot, base = base, text = text }
	end
	add("Helmet", "Helmet", { "+75 to maximum Life", "+35% to Fire Resistance", "+35% to Cold Resistance" })
	add("Body Armour", "Body Armour", { "+90 to maximum Life", "+35% to Lightning Resistance", "+30% to Fire Resistance" })
	local gloves = { "+65 to maximum Life", "+35% to Cold Resistance", "+35% to Lightning Resistance" }
	if isAttack then gloves[#gloves + 1] = "Adds 5 to 9 Physical Damage to Attacks" end
	add("Gloves", "Gloves", gloves)
	add("Boots", "Boots", { "+65 to maximum Life", "+30% to Fire Resistance", "25% increased Movement Speed" })
	local ring1 = { "+55 to maximum Life", "+30% to Cold Resistance", "+30% to Lightning Resistance" }
	if isAttack then ring1[#ring1 + 1] = "+150 to Accuracy Rating" end
	add("Ring 1", "Ring", ring1)
	add("Ring 2", "Ring", { "+55 to maximum Life", "+30% to Fire Resistance", "+30% to Cold Resistance" })
	add("Belt", "Belt", { "+80 to maximum Life", "+30% to Lightning Resistance" })
	add("Amulet", "Amulet", { "+55 to maximum Life", "+10% to all Elemental Resistances" })
	if isMinion then
		add("Weapon 1", "Sceptre", { "+2 to Level of all Minion Skills", "Minions deal 60% increased Damage" })
		add("Weapon 2", "Focus", { "+1 to Level of all Minion Skills" })
	elseif isSpell then
		local w = { "+2 to Level of all Spell Skills", "70% increased Spell Damage", "18% increased Cast Speed" }
		if element then w[#w + 1] = "50% increased " .. element .. " Damage" end
		add("Weapon 1", "Wand", w)
		add("Weapon 2", "Focus", { "+1 to Level of all Spell Skills", "40% increased Spell Damage" })
	elseif isAttack then
		local wt
		local keys = {}
		for k in pairs(ge.weaponTypes or {}) do if k ~= "None" then keys[#keys + 1] = k end end
		table.sort(keys)
		wt = keys[1]
		if not wt then wt = "One Hand Mace" end
		local w = { "110% increased Physical Damage", "Adds 18 to 32 Physical Damage", "14% increased Attack Speed" }
		if element then w[#w + 1] = "Adds 20 to 35 " .. element .. " Damage" end
		add("Weapon 1", wt, w, wt == "Staff" and "Warstaff" or nil)
		if wt == "Bow" then add("Weapon 2", "Quiver", { "Adds 5 to 9 Physical Damage to Attacks" }) end
	end
	local out = {}
	for _, it in ipairs(items) do
		exc.equip(it.slot, it.text)
		exc.opt.gear_ids[#exc.opt.gear_ids + 1] = build.itemsTab.slots[it.slot].selItemId
		out[it.slot] = it.base
	end
	return out
end

-- Atributo escolhido nos nós de atributo do caminho (1 For, 2 Des, 3 Int): o maior requisito da gema principal.
function exc.set_attribute_pref()
	local act = main_active()
	local gd = act and act.activeEffect and act.activeEffect.gemData
	local idx = 1
	if gd then
		local best = -1
		for i, k in ipairs { "reqStr", "reqDex", "reqInt" } do
			if (gd[k] or 0) >= best then best = gd[k] or 0; idx = i end
		end
	end
	build.spec.attributeIndex = idx
	return idx
end

-- Suportes que limitam quando a habilidade pode ser usada (andar antes, acumular combo, ficar parado, bloquear...).
-- O PoB calcula o DPS como se a condição estivesse sempre atendida, o que infla o resultado.
local function has_usage_condition(ge)
	local d = (ge.description or ""):lower()
	return d:find("can only be used after", 1, true) or d:find("cannot be used until", 1, true)
		or d:find("cannot be used unless", 1, true) or d:find("become unusable", 1, true)
end

-- Suportes compatíveis com a habilidade principal (regra do próprio PoB), sem linhagem nem legado,
-- nível exigido <= personagem, e de família diferente das já no grupo. Ordenados pelo nome.
function exc.opt_support_candidates()
	local act = main_active()
	if not act then error("sem habilidade principal") end
	local g = main_group()
	local fam, have = {}, {}
	for _, gem in ipairs(g.gemList) do
		if gem.gemData then
			have[gem.gemData.name] = true
			if gem.gemData.gemFamily then fam[gem.gemData.gemFamily] = true end
		end
	end
	local seen, res = {}, {}
	for _, gd in pairs(build.data.gems) do
		local ge = gd.grantedEffect
		if ge and ge.support and not ge.isLineage and not ge.legacy and not ge.fromItem and not ge.fromTree and not has_usage_condition(ge) and not seen[gd.name] and not have[gd.name]
			and not (gd.gemFamily and fam[gd.gemFamily]) then
			local req = ge.levels and ge.levels[1] and ge.levels[1].levelRequirement or 1
			if req <= (build.characterLevel or 1) and calcLib.canGrantedEffectSupportActiveSkill(ge, act) then
				seen[gd.name] = true
				res[#res + 1] = gd.name
			end
		end
	end
	table.sort(res)
	return res
end

local function gem_by_name(name)
	local found
	for id, gd in pairs(build.data.gems) do
		if gd.name == name and gd.grantedEffect and (not found or id < found.id) then found = { id = id, gd = gd } end
	end
	return found and found.gd
end

-- Mede cada suporte acrescentado ao grupo principal (um por vez), como a lista de gemas do PoB faz.
function exc.opt_eval_supports(names)
	local g = main_group()
	local calcFunc = build.calcsTab:GetMiscCalculator()
	local fast = { nodeAlloc = true, requirementsItems = true, requirementsGems = true, skipEHP = true }
	local res = {}
	for _, name in ipairs(names) do
		local gd = gem_by_name(name)
		if gd then
			local idx = #g.gemList + 1
			g.gemList[idx] = {
				level = build.skillsTab:ProcessGemLevel(gd), quality = 0, count = 1, enabled = true, enableGlobal1 = true, enableGlobal2 = true,
				gemId = gd.id, nameSpec = gd.name, skillId = gd.grantedEffectId, gemData = gd,
			}
			local ok, out = pcall(calcFunc, nil, false, fast)
			g.gemList[idx] = nil
			if ok then
				local s = opt_stats(out)
				s.name = name
				res[#res + 1] = s
			end
		end
	end
	return res
end

-- Acrescenta o suporte ao grupo principal de vez (e recalcula).
function exc.opt_add_support(name)
	local g = main_group()
	local st = build.skillsTab
	g.gemList[#g.gemList + 1] = {
		nameSpec = name, level = nil, quality = 0, enabled = true, enableGlobal1 = true, enableGlobal2 = false, count = 1,
		statSet = {}, statSetCalcs = {}, skillMinionSkillStatSetIndexLookup = {}, skillMinionSkillStatSetIndexLookupCalcs = {}, new = true,
	}
	st:ProcessSocketGroup(g)
	local last = g.gemList[#g.gemList]
	if last.errMsg or not last.gemData then
		table.remove(g.gemList)
		st:ProcessSocketGroup(g)
		error("gema desconhecida: " .. name)
	end
	last.level = st:ProcessGemLevel(last.gemData)
	st:ProcessSocketGroup(g)
	st:UpdateGlobalGemCountAssignments()
	recalc()
end

-- Tira todos os suportes do grupo principal (fica a gema ativa).
function exc.opt_clear_supports()
	local g = main_group()
	while #g.gemList > 1 do table.remove(g.gemList) end
	build.skillsTab:ProcessSocketGroup(g)
	build.skillsTab:UpdateGlobalGemCountAssignments()
	recalc()
end

-- ---- Árvore
-- Alvo = id do nó + variante * 2^20 (nós com escolha de variante; 0 = sem variante).
local VARIANT = 1048576

function exc.opt_mark_base()
	local t = {}
	for id in pairs(build.spec.allocNodes) do t[id] = true end
	exc.opt.base = t
end

local function counts()
	local used, asc = build.spec:CountAllocNodes()
	return used, asc
end

-- Deixa a árvore = base + `targets`. `paths[i]` são os nós que o alvo i acrescentou quando foi medido:
-- repostos em bloco (uma reconstrução, e a mesma árvore que foi medida, sem sortear caminho de novo).
-- Alvo sem caminho conhecido, ou que perdeu a ligação, é alocado pelo caminho mais curto.
-- Devolve { points, asc_points, stats, paths } (stats com EHP completo, paths = os nós de cada alvo).
function exc.opt_set_tree(targets, paths)
	local spec = build.spec
	local base = exc.opt.base or {}
	local extra = {}
	for id, n in pairs(spec.allocNodes) do
		if not base[id] and n.type ~= "ClassStart" and n.type ~= "AscendClassStart" then extra[#extra + 1] = id end
	end
	table.sort(extra)
	for _, id in ipairs(extra) do
		local n = spec.allocNodes[id]
		if n then
			spec:DeallocSingleNode(n)
			if n.isAttribute then
				-- Volta ao nó sem atributo escolhido (senão a medição dos candidatos dependeria do histórico).
				spec.hashOverrides[id] = nil
				spec:ReplaceNode(n, spec.tree.nodes[id])
			end
		end
	end
	spec:BuildAllDependsAndPaths()
	for _, path in ipairs(paths or {}) do
		for _, id in ipairs(path) do
			local n = spec.nodes[id]
			if n and not n.alloc then
				n.alloc = true
				n.allocMode = 0
				if n.isAttribute then
					spec:SwitchAttributeNode(id, spec.attributeIndex or 1)
				elseif n.isMultipleChoiceVariant and not spec.hashOverrides[id] then
					spec:SwitchVariantNode(id, n.options[1].effectId)
				end
				spec.allocNodes[id] = n
			end
		end
	end
	spec:BuildAllDependsAndPaths()
	local real, switched = {}, false
	for i, t in ipairs(targets) do
		local id, variant = t % VARIANT, math.floor(t / VARIANT)
		local n = spec.nodes[id]
		if not n then error("nó " .. tostring(id) .. " não existe") end
		local p = {}
		for _, pid in ipairs(paths and paths[i] or {}) do
			if spec.allocNodes[pid] then p[#p + 1] = pid end
		end
		if not n.alloc then
			if not n.path then error("nó " .. id .. " inalcançável") end
			local before = {}
			for k in pairs(spec.allocNodes) do before[k] = true end
			spec:AllocNode(n)
			for k in pairs(spec.allocNodes) do
				if not before[k] then p[#p + 1] = k end
			end
		end
		if variant > 0 then
			spec:SwitchVariantNode(id, spec.tree.nodes[id].options[variant].effectId)
			switched = true
		end
		table.sort(p)
		real[i] = p
	end
	if switched then spec:BuildAllDependsAndPaths() end
	-- Cálculo completo: habilidades concedidas por nós (grupos de gemas) só entram e saem nele; a calculadora
	-- rápida usaria as da árvore anterior.
	recalc()
	if GlobalCache and GlobalCache.cachedData then wipeGlobalCache() end
	local calcFunc, baseOut = build.calcsTab.calcs.getMiscCalculator(build)
	exc.opt.calc = calcFunc
	local used, asc = counts()
	return { points = used, asc_points = asc, stats = opt_stats(baseOut), paths = real }
end

-- Pontos gastos pelo caminho (a opção de um nó de múltipla escolha não custa ponto).
local function path_cost(n)
	local c = 0
	for _, p in ipairs(n.path) do
		if not p.isMultipleChoiceOption then c = c + 1 end
	end
	return c
end

-- Já há outra opção do mesmo nó de múltipla escolha alocada?
local function sibling_taken(n)
	for _, parent in ipairs(n.linked or {}) do
		if parent.isMultipleChoice then
			for _, o in ipairs(parent.linked or {}) do
				if o ~= n and o.isMultipleChoiceOption and o.alloc then return true end
			end
		end
	end
	return false
end

-- Candidatos: notáveis, keystones e opções alcançáveis a até `maxdist` nós, mais nós pequenos vizinhos.
-- Ascendência: só a escolhida. Nós com variantes viram um candidato por variante.
-- Devolve { id (alvo), name, type, cost, asc } ordenados por id.
function exc.opt_tree_candidates(maxdist)
	local spec = build.spec
	local asc = spec.curAscendClassName
	local res = {}
	for id, n in pairs(spec.nodes) do
		if not n.alloc and n.path and (n.modKey ~= "" or n.isMultipleChoiceVariant) and n.type ~= "ClassStart" and n.type ~= "AscendClassStart"
			and n.type ~= "Socket" and n.type ~= "Mastery" and not n.isOnlyWeaponSet
			and (not n.ascendancyName or n.ascendancyName == asc)
			and not (n.isMultipleChoiceOption and sibling_taken(n)) then
			local d = #n.path
			local big = n.type == "Notable" or n.type == "Keystone" or n.isMultipleChoiceOption or n.isMultipleChoiceVariant
			if (big and d <= maxdist) or d == 1 then
				local cost = path_cost(n)
				local name, kind, isAsc = n.dn or n.name or "", n.type or "", n.ascendancyName and true or false
				if n.isMultipleChoiceVariant then
					for i, o in ipairs(n.options or {}) do
						res[#res + 1] = { id = id + i * VARIANT, name = name .. " (" .. (o.dn or o.name or i) .. ")", type = kind, cost = cost, asc = isAsc }
					end
				else
					res[#res + 1] = { id = id, name = name, type = kind, cost = cost, asc = isAsc }
				end
			end
		end
	end
	table.sort(res, function(a, b) return a.id < b.id end)
	return res
end

-- Mede cada candidato (o caminho inteiro até ele) com a calculadora rápida. `ehp` = calcula EHP (mais lento).
function exc.opt_eval_nodes(targets, ehp)
	local spec = build.spec
	local calcFunc = exc.opt.calc
	if not calcFunc then error("opt_set_tree não foi chamado") end
	local res = {}
	-- Sem EHP, reaproveita o ambiente e os requisitos (os nós não os mudam): ~30% mais rápido, mesmos números.
	local fast = not ehp and { requirementsItems = true, requirementsGems = true, skipEHP = true } or nil
	for _, t in ipairs(targets) do
		local id, variant = t % VARIANT, math.floor(t / VARIANT)
		local n = spec.nodes[id]
		if n and not n.alloc and n.path then
			local add = {}
			for _, p in ipairs(n.path) do add[p] = true end
			add[n] = true
			if variant > 0 then
				spec:SwitchVariantNode(id, spec.tree.nodes[id].options[variant].effectId)
			end
			local ok, out = pcall(calcFunc, { addNodes = add }, false, fast, not ehp)
			if ok then
				local s = opt_stats(out)
				s.id = t
				s.cost = path_cost(n)
				s.path = {}
				for _, p in ipairs(n.path) do s.path[#s.path + 1] = p.id end
				res[#res + 1] = s
			end
			if variant > 0 then
				spec.hashOverrides[id] = nil
				spec:ReplaceNode(spec.nodes[id], spec.tree.nodes[id])
			end
		end
	end
	return res
end

-- ---- Atributos
-- Nós de atributo alocados pelo otimizador, atributos da build e requisitos (gemas e itens).
function exc.opt_attr_state()
	local spec = build.spec
	local base = exc.opt.base or {}
	local ids = {}
	for id, n in pairs(spec.allocNodes) do
		if not base[id] and n.isAttribute then ids[#ids + 1] = id end
	end
	table.sort(ids)
	local o = build.calcsTab.mainOutput
	local function g(k) return num_or_nil(o[k]) or 0 end
	return { nodes = ids, have = { g("Str"), g("Dex"), g("Int") }, req = { g("ReqStr"), g("ReqDex"), g("ReqInt") } }
end

-- Escolhe o atributo de cada nó (`choice[i]` 1 For, 2 Des, 3 Int para `ids[i]`) e recalcula.
function exc.opt_set_attributes(ids, choice)
	local spec = build.spec
	for i, id in ipairs(ids) do spec:SwitchAttributeNode(id, choice[i]) end
	spec:BuildAllDependsAndPaths()
	recalc()
	return exc.opt_attr_state()
end

-- ---- Listas para o lote
-- Ascendências jogáveis (com notáveis na árvore): { classe, ascendência }.
function exc.opt_ascendancies()
	local tree = build.spec.tree
	local has = {}
	for _, n in pairs(tree.nodes) do
		if n.ascendancyName and (n.type == "Notable" or n.isNotable) then has[n.ascendancyName] = true end
	end
	local res = {}
	for _, c in pairs(tree.classes) do
		for _, a in pairs(c.classes or {}) do
			if a.name ~= "None" and has[a.name] then res[#res + 1] = { c.name, a.name } end
		end
	end
	table.sort(res, function(a, b) return a[1] .. "/" .. a[2] < b[1] .. "/" .. b[2] end)
	return res
end

-- Gemas de habilidade ativa (nome em inglês), sem suportes, legado nem concedidas por item/árvore.
function exc.opt_skill_gems()
	local seen, res = {}, {}
	for _, gd in pairs(build.data.gems) do
		local ge = gd.grantedEffect
		if ge and not ge.support and not ge.legacy and not ge.fromItem and not ge.fromTree and not ge.hidden
			and gd.gemType ~= "Support" and not seen[gd.name] then
			seen[gd.name] = true
			res[#res + 1] = gd.name
		end
	end
	table.sort(res)
	return res
end
