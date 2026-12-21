//! Minerador de sinergias: lê os textos e stats dos dados do Path of Building, classifica cada efeito em
//! arestas "X → Y" e procura skills em que um mesmo atributo escala dano e deslocamento, além de laços
//! (gatilho → recurso → velocidade → gatilho). O resultado é uma lista curta para revisão, não um veredito.
//!
//! Não abre o PoB completo: carrega só as tabelas de dados num estado Lua vazio.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use anyhow::{Context, Result};
use mlua::{Lua, LuaSerdeExt, StdLib};
use serde::{Deserialize, Serialize};

use crate::L;

/// Extrai as tabelas para um formato plano. As funções do PoB nos arquivos de skill viram stubs.
const EXTRACT: &str = r##"
local src = ...
local names = { __index = function(_, k) return k end }
SkillType = setmetatable({}, names)
ModFlag = setmetatable({}, { __index = function() return 0 end })
KeywordFlag = setmetatable({}, { __index = function() return 0 end })
local stub = function() return {} end
local function file(p) return assert(loadfile(src .. "/" .. p))() end

-- id de stat -> texto (última variante: a genérica/plural)
local function descr(p)
	local f = loadfile(src .. "/Data/StatDescriptions/" .. p .. ".lua")
	local map = {}
	if not f then return map end
	for _, e in ipairs(f()) do
		local v = e[1]
		local t = v and v[1] and v[1].text
		for _, alt in ipairs(v or {}) do
			if alt.text and not (alt.text:find("reduced") or alt.text:find("less")) then t = alt.text end
		end
		if t and e.stats and e.stats[1] then map[e.stats[1]] = t end
	end
	return map
end
local base = { descr("skill_stat_descriptions"), descr("gem_stat_descriptions"), descr("active_skill_gem_stat_descriptions"), descr("stat_descriptions") }
local scopes = {}
local function stat_text(scope, id)
	if scope and not scopes[scope] then scopes[scope] = descr("Specific_Skill_Stat_Descriptions/" .. scope) end
	local t = scope and scopes[scope][id]
	for _, m in ipairs(base) do t = t or m[id] end
	return t
end

local out = { skills = {}, effects = {} }
local function effect(kind, name, text, extra)
	out.effects[#out.effects + 1] = { kind = kind, name = name, text = text, extra = extra or "" }
end

local gem = {}
for _, g in pairs(file("Data/Gems.lua")) do
	if g.grantedEffectId then gem[g.grantedEffectId] = true end
	for i = 1, 4 do
		local id = g["additionalGrantedEffectId" .. i]
		if id then gem[id] = true end
	end
end
for _, f in ipairs({ "act_dex", "act_int", "act_str", "sup_dex", "sup_int", "sup_str", "other" }) do
	local skills = {}
	file("Data/Skills/" .. f .. ".lua")(skills, stub, stub, stub)
	for id, s in pairs(skills) do
		if not s.hidden and s.name and (gem[id] or s.fromItem or s.fromTree) then
			local r = { id = id, name = s.name, desc = s.description or "", support = s.support or false,
				origin = gem[id] and "gema" or s.fromTree and "arvore" or "item",
				types = {}, weapons = {}, stats = {}, texts = {}, require = {}, exclude = {} }
			for k in pairs(s.skillTypes or {}) do r.types[#r.types + 1] = k end
			for k in pairs(s.weaponTypes or {}) do r.weapons[#r.weapons + 1] = k end
			for _, k in ipairs(s.requireSkillTypes or {}) do r.require[#r.require + 1] = k end
			for _, k in ipairs(s.excludeSkillTypes or {}) do r.exclude[#r.exclude + 1] = k end
			table.sort(r.types) table.sort(r.weapons)
			local l = s.levels and s.levels[1] or {}
			r.cooldown = l.cooldown
			r.add_time = l.additionalAttackTime or 0
			r.speed_mult = l.attackSpeedMultiplier or 0
			local seen = {}
			local function add(scope, k, v)
				if not r.stats[k] or v > r.stats[k] then r.stats[k] = v end
				if not seen[k] then
					seen[k] = true
					local t = stat_text(scope, k)
					if t and t ~= "" then r.texts[#r.texts + 1] = t end
				end
			end
			for _, set in ipairs(s.statSets or {}) do
				for _, c in ipairs(set.constantStats or {}) do add(set.statDescriptionScope, c[1], tonumber(c[2]) or 0) end
				for _, k in ipairs(set.stats or {}) do add(set.statDescriptionScope, k, 0) end
			end
			out.skills[#out.skills + 1] = r
		end
	end
end
table.sort(out.skills, function(a, b) return a.id < b.id end)

for _, n in pairs(file("TreeData/1_0/tree.lua").nodes) do
	local kind = n.ascendancyName and "ascendencia" or n.isKeystone and "keystone" or n.isNotable and "notavel" or "passiva"
	for _, t in ipairs(n.stats or {}) do effect(kind, n.name or "?", t, n.ascendancyName) end
end

for _, f in ipairs({ "amulet", "axe", "belt", "body", "boots", "bow", "claw", "crossbow", "dagger", "flail", "flask", "focus", "gloves", "helmet", "jewel", "mace", "quiver", "ring", "sceptre", "shield", "spear", "staff", "sword", "talisman", "wand" }) do
	local ok, list = pcall(file, "Data/Uniques/" .. f .. ".lua")
	for _, raw in ipairs(ok and type(list) == "table" and list or {}) do
		local lines, versions = {}, 0
		for line in raw:gmatch("[^\r\n]+") do
			lines[#lines + 1] = line
			if line:find("^Version:") then versions = versions + 1 end
		end
		for i = 3, #lines do
			local line, keep = lines[i], true
			local v = line:match("{version:([%d,]+)}")
			if v then keep = ("," .. v .. ","):find("," .. versions .. ",", 1, true) ~= nil end
			line = line:gsub("{[^}]*}", "")
			if keep and not line:find("^%a[%a ]*:") then effect("unico", lines[1], line, f) end
		end
	end
end

-- famílias de mods: um texto por grupo (o de maior nível) e os slots com peso
for _, f in ipairs({ "ModItem", "ModJewel", "ModCorrupted", "ModVeiled" }) do
	local fam = {}
	for _, m in pairs(file("Data/" .. f .. ".lua")) do
		if type(m) == "table" and m[1] and m.group then
			local key = m.group .. "|" .. (m[1]:gsub("[%d%.%-%(%)]+", "#"))
			local g = fam[key]
			if not g then g = { level = -1, slots = {} } fam[key] = g end
			if (m.level or 0) > g.level then g.level, g.text, g.name = m.level or 0, m[1], m.group end
			for i, k in ipairs(m.weightKey or {}) do
				if k ~= "default" and (m.weightVal[i] or 0) > 0 then g.slots[k] = true end
			end
		end
	end
	for _, g in pairs(fam) do
		local s = {}
		for k in pairs(g.slots) do s[#s + 1] = k end
		table.sort(s)
		if #s > 0 then effect("mod", g.name, g.text, table.concat(s, ",")) end
	end
end
table.sort(out.effects, function(a, b)
	if a.kind ~= b.kind then return a.kind < b.kind end
	if a.name ~= b.name then return a.name < b.name end
	return a.text < b.text
end)
return out
"##;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Skill {
    pub id: String,
    pub name: String,
    pub desc: String,
    pub support: bool,
    pub origin: String,
    pub types: Vec<String>,
    pub weapons: Vec<String>,
    pub stats: HashMap<String, f64>,
    pub texts: Vec<String>,
    pub require: Vec<String>,
    pub exclude: Vec<String>,
    pub cooldown: Option<f64>,
    /// Tempo fixo somado ao ataque, em segundos.
    pub add_time: f64,
    /// Multiplicador de velocidade de ataque da skill, em % (more).
    pub speed_mult: f64,
}

impl Skill {
    fn is(&self, t: &str) -> bool {
        self.types.iter().any(|x| x == t)
    }
    fn stat(&self, id: &str) -> Option<f64> {
        self.stats.get(id).copied()
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Effect {
    pub kind: String,
    pub name: String,
    pub text: String,
    /// Ascendência, slots do mod ou tipo do único.
    pub extra: String,
}

#[derive(Deserialize)]
pub struct Corpus {
    pub skills: Vec<Skill>,
    pub effects: Vec<Effect>,
}

/// Lê os dados de `dir` (instalação do PoB, com `src/`).
pub fn load(dir: &Path) -> Result<Corpus> {
    let src = dir.join("src");
    let lua = Lua::new_with(StdLib::ALL_SAFE, mlua::LuaOptions::default()).l()?;
    let v: mlua::Value =
        lua.load(EXTRACT).set_name("=synergy").call(src.to_string_lossy().replace('\\', "/")).l().context("lendo os dados do PoB")?;
    lua.from_value(v).l()
}

// ---------------------------------------------------------------- classificador

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Grants,
    ScalesWith,
    Converts,
    Triggers,
    MovesPlayer,
    AppliesAlso,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Edge {
    pub from: &'static str,
    pub to: &'static str,
    pub kind: Kind,
}

/// Quantidades reconhecidas. A ordem importa: a primeira que casa numa posição fica com ela.
const QUANTITIES: &[(&str, &[&str])] = &[
    ("skill_speed", &["skill speed"]),
    ("attack_speed", &["attack speed", "attack and cast speed", "attack, cast and movement speed"]),
    ("cast_speed", &["cast speed"]),
    ("move_penalty", &["movement speed penalty"]),
    ("movement_speed", &["movement speed"]),
    ("travel_distance", &["travel distance", "dodge roll distance", "distance travelled", "metre travelled", "dash distance", "leap distance"]),
    ("projectiles", &["additional projectile", "additional arrow", "number of projectiles", "projectiles fired"]),
    ("projectile_speed", &["projectile speed"]),
    ("area", &["area of effect"]),
    ("chain", &["chain an additional", "additional time", " chains "]),
    ("pierce", &["pierce"]),
    ("cooldown_recovery", &["cooldown recovery", "cooldown use"]),
    ("duration", &["effect duration", "skill duration"]),
    ("crit_chance", &["critical hit chance"]),
    ("crit_damage", &["critical damage bonus"]),
    ("frenzy_charge", &["frenzy charge"]),
    ("power_charge", &["power charge"]),
    ("endurance_charge", &["endurance charge"]),
    ("onslaught", &["onslaught"]),
    ("tailwind", &["tailwind"]),
    ("rage", &[" rage"]),
    ("glory", &[" glory"]),
    ("combo", &[" combo"]),
    ("green_supports", &["green support gem"]),
    ("dexterity", &["dexterity"]),
    ("strength", &["strength"]),
    ("intelligence", &["intelligence"]),
    ("energy_shield", &["energy shield"]),
    ("evasion", &["evasion"]),
    ("armour", &["armour"]),
    ("mana", &[" mana"]),
    ("life", &[" life"]),
    ("spirit", &[" spirit"]),
    ("damage", &["damage"]),
];

const EVENTS: &[(&str, &[&str])] = &[
    ("on_kill", &["on kill", "killing blow", "you kill", "killed recently", "killed in the past", "enemy killed", "enemies killed", "kills an"]),
    ("on_crit", &["on critical hit", "critically hit", "dealt a critical hit", "with a critical hit"]),
    ("on_travel", &["travel skill"]),
    ("on_dodge", &["when you dodge", "you dodge roll", "dodge rolled", "while dodge rolling"]),
    ("on_block", &["you block", "you've blocked", "when you've blocked"]),
    ("on_stun", &["heavy stun an", "heavily stun", "heavy stunned an"]),
    ("on_flask", &["use a flask", "used a flask"]),
    ("on_skill_use", &["on skill use", "you use a skill", "when you attack", "you use an attack", "when you cast"]),
    ("on_hit", &["on hit", "you hit", "hits an", "hitting", "hit an enemy", "hit a "]),
];

fn find_all(t: &str, table: &'static [(&'static str, &'static [&'static str])]) -> Vec<(usize, &'static str)> {
    let mut out: Vec<(usize, usize, &'static str)> = Vec::new();
    for (q, pats) in table {
        for p in *pats {
            for (i, m) in t.match_indices(p) {
                if !out.iter().any(|(s, e, _)| i < *e && i + m.len() > *s) {
                    out.push((i, i + m.len(), q));
                }
            }
        }
    }
    out.sort();
    out.into_iter().map(|(i, _, q)| (i, q)).collect()
}

fn has(t: &str, any: &[&str]) -> bool {
    any.iter().any(|p| t.contains(p))
}

/// Efeito que não é do próprio personagem (lacaios, totens, aliados, inimigos).
pub fn foreign_scope(text: &str) -> bool {
    let t = text.to_lowercase();
    has(&t, &["minion", "companion", "totem", "ballista", "allies", "tamed beast", "enemies have", "enemies in your presence have", "enemies you curse", "mirage", "clone"])
        && !has(&t, &["also apply to you", "while you have a totem", "while your companion"])
}

/// O texto diz que a skill desloca o personagem ao ser usada?
pub fn moves_player(text: &str) -> bool {
    let t = text.to_lowercase();
    has(
        &t,
        &[
            "dash to", "dash through", "dash in ", "dash forward", "dash towards", "dashing", "leap to", "leap into", "leap forward", "leap through",
            "leap backward", "jump back", "jump into", "jump forward", "teleport to", "teleport inside", "charge forward", "charge in the target",
            "moving forward", "moves you", "move you", "towards target", "lunge", "advance while", "flip backward", "travels to target",
        ],
    )
}

/// Classifica um texto de efeito em arestas.
pub fn classify(text: &str) -> Vec<Edge> {
    let mut out: Vec<Edge> = Vec::new();
    let mut push = |from, to, kind| {
        let e = Edge { from, to, kind };
        if from != to && !out.contains(&e) {
            out.push(e);
        }
    };
    for line in text.to_lowercase().split(['\n', '.']).map(str::trim).filter(|l| l.len() > 3) {
        // Sem espaço inicial, padrões como " mana" não casariam no começo da linha.
        let line = format!(" {line}");
        let t = line.as_str();
        if moves_player(t) {
            push("skill_use", "travel", Kind::MovesPlayer);
        }
        let negative = has(t, &["reduced", " less ", "slower", "cannot", " lose "]) && !has(t, &["increased", " more ", "increases and reductions"]);
        let qs = find_all(t, QUANTITIES);

        // Conversão: "X% of A gained as B", "A also applies to B", "affected by A instead of B".
        let conv = [
            (" also appl", Kind::AppliesAlso),
            (" is also added", Kind::AppliesAlso),
            (" counts as ", Kind::AppliesAlso),
            (" added as ", Kind::Converts),
            (" gained as ", Kind::Converts),
            (" converted to ", Kind::Converts),
        ]
        .into_iter()
        .find_map(|(p, k)| t.find(p).map(|i| (i, k)));
        if let Some((i, kind)) = conv {
            for (_, a) in qs.iter().filter(|(p, _)| *p < i) {
                for (_, b) in qs.iter().filter(|(p, _)| *p > i) {
                    push(a, b, kind);
                }
            }
            continue;
        }
        if t.contains("affected by movement speed") && t.contains("instead of attack speed") {
            push("movement_speed", "use_rate", Kind::Converts);
            continue;
        }

        // Escala: "Y per N X", "Y for each X", "consumindo X".
        if let Some(i) = [" per ", " for each ", " for every "].iter().filter_map(|p| t.find(p)).min() {
            let end = t[i..].find([',', ';']).map_or(t.len(), |e| i + e);
            let froms: Vec<_> = qs.iter().chain(&find_all(t, EVENTS)).filter(|(p, _)| *p >= i && *p < end).map(|(_, q)| *q).collect();
            if !froms.is_empty() {
                if !negative {
                    for (_, y) in qs.iter().filter(|(p, _)| *p < i || *p > end) {
                        for x in &froms {
                            push(x, y, if x.starts_with("on_") { Kind::Triggers } else { Kind::ScalesWith });
                        }
                    }
                }
                continue;
            }
        }
        if negative {
            continue;
        }

        let charges = ["frenzy_charge", "power_charge", "endurance_charge", "rage", "glory", "combo"];
        if t.contains("consum") {
            if let Some((_, c)) = qs.iter().find(|(_, q)| charges.contains(q)) {
                for (_, y) in qs.iter().filter(|(_, q)| !charges.contains(q)) {
                    push(c, y, Kind::ScalesWith);
                }
                continue;
            }
        }

        let conditional = has(t, &[" when ", " on ", " if ", " after ", " each ", " with ", " while ", "hitting", " recently", "you kill"]);
        let events: BTreeSet<_> = if conditional { find_all(t, EVENTS).into_iter().map(|(_, e)| e).collect() } else { BTreeSet::new() };
        // "Trigger" é o verbo do jogo; "triggered skills deal..." é só um filtro.
        let triggers = has(t, &[" trigger ", " triggers ", " triggering "]);
        let explodes = has(t, &["explode", "explosion"]);
        let gains = has(t, &["gain", "grant", "increased", " more ", "additional", "+", "faster", "generate", "recover"]);
        for ev in &events {
            if triggers {
                push(ev, "triggered_skill", Kind::Triggers);
            }
            if explodes {
                push(ev, "explosion", Kind::Triggers);
            }
            if gains {
                for (_, q) in &qs {
                    push(ev, q, Kind::Triggers);
                }
            }
        }
        if events.is_empty() && gains {
            for (_, q) in &qs {
                push("fonte", q, Kind::Grants);
            }
        }
    }
    out
}

/// Expressão pós-fixada de tipos de skill, com a mesma regra do PoB (basta uma sobra verdadeira na pilha).
fn type_expr(expr: &[String], s: &Skill) -> bool {
    let mut st: Vec<bool> = Vec::new();
    for t in expr {
        match t.as_str() {
            "AND" | "OR" => {
                let (b, a) = (st.pop().unwrap_or(false), st.pop().unwrap_or(false));
                st.push(if t == "AND" { a && b } else { a || b });
            }
            "NOT" => {
                let a = st.pop().unwrap_or(false);
                st.push(!a);
            }
            _ => st.push(s.is(t)),
        }
    }
    st.contains(&true)
}

fn supports(sup: &Skill, s: &Skill) -> bool {
    !(type_expr(&sup.exclude, s)) && (sup.require.is_empty() || type_expr(&sup.require, s))
}

/// O bônus vale para esta skill? (arma, forma, canalização, dono)
fn applies(text: &str, s: &Skill) -> bool {
    if foreign_scope(text) {
        return false;
    }
    let t = text.to_lowercase();
    let w = |n: &str| s.weapons.iter().any(|x| x.contains(n));
    const WEAPONS: &[(&str, &str)] = &[
        ("quarterstave", "Staff"), ("crossbow", "Crossbow"), ("with bow", "Bow"), ("spear", "Spear"), ("dagger", "Dagger"), ("axe", "Axe"),
        ("sword", "Sword"), ("flail", "Flail"), ("mace", "Mace"), ("claw", "Claw"), ("talisman", "Talisman"), ("unarmed", "None"),
    ];
    if let Some((_, n)) = WEAPONS.iter().find(|(p, _)| t.contains(p)) {
        // "Bow" também está em "Crossbow".
        return if *n == "Bow" { s.weapons.iter().any(|x| x == "Bow") } else { w(n) };
    }
    if t.contains("one handed") && !s.weapons.iter().any(|x| x.starts_with("One Hand") || x == "Spear" || x == "Dagger" || x == "Claw") {
        return false;
    }
    !(t.contains("shapeshifted") && !s.is("Shapeshift")
        || t.contains("channelling") && !s.is("Channel")
        || t.contains("melee") && !s.is("Melee")
        || t.contains("while blocking")
        || t.contains("stealth")
        || t.contains("sprinting"))
}

// ---------------------------------------------------------------- candidatos

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Motion {
    /// Avança enquanto bate, sem precisar de alvo.
    Avanco,
    /// Viaja/salta/corre até o ponto escolhido.
    Viagem,
    /// Investida que precisa de um inimigo.
    Alvo,
    /// Só o passo do golpe corpo a corpo.
    Passo,
    /// O jogador anda enquanto a skill bate.
    Andando,
    /// Afasta do alvo.
    Recuo,
}

#[derive(Debug, Clone, Serialize)]
pub struct Link {
    pub papel: String,
    pub fonte: String,
    pub tipo: String,
    pub texto: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Candidate {
    pub id: String,
    pub foco: &'static str,
    pub nota: f64,
    pub titulo: String,
    pub resumo: String,
    pub cadeia: Vec<String>,
    pub alertas: Vec<String>,
    pub elos: Vec<Link>,
}

pub struct Mined {
    pub skills: usize,
    pub supports: usize,
    pub effects: usize,
    pub edges: usize,
    pub by_kind: BTreeMap<String, usize>,
    pub candidates: Vec<Candidate>,
}

/// Velocidade base de caminhada: `base_speed` 37 (unidades de 10 cm) nos dados do jogo.
const WALK_MPS: f64 = 3.7;
/// Ataques por segundo de uma arma típica, para comparar skills entre si.
const WEAPON_APS: f64 = 1.4;

/// Skills que avançam sozinhas segundo teste no jogo (1.0, dez/2026). A distância por golpe vem da animação
/// e não está nos dados, então entram como avanço, sem m/s.
const OBSERVED_ADVANCE: &[&str] = &["Tempest Flurry"];

/// Usos por segundo com `inc` (1.0 = +100%) de velocidade, na mesma fórmula do PoB, com o piso de tempo do jogo.
fn use_rate(s: &Skill, inc: f64) -> f64 {
    let more = 1.0 + s.speed_mult / 100.0;
    let t = (1.0 / WEAPON_APS + s.add_time / more) / (more * (1.0 + inc));
    1.0 / t.max(s.stat("skill_minimum_use_time_ms").unwrap_or(0.0) / 1000.0)
}

fn motion(s: &Skill) -> Option<Motion> {
    if OBSERVED_ADVANCE.contains(&s.name.as_str()) {
        return Some(Motion::Avanco);
    }
    let d = s.desc.to_lowercase();
    if has(&d, &["jump back", "leap backward", "leap backwards", "flip backward", "flip backwards"]) && !d.contains("dash towards the target location") {
        return Some(Motion::Recuo);
    }
    if s.is("UsableWhileMoving") && s.stat("movement_speed_+%_final_while_performing_action").is_some() && d.contains("moving forward") {
        return Some(Motion::Andando);
    }
    if d.contains("advance while") || d.contains("moving forward") {
        return Some(Motion::Avanco);
    }
    let text_moves = moves_player(&d);
    if has(&d, &["dash to your target", "dash to an enemy", "dash to a target", "devour a corpse"]) && !d.contains("ambushing, dash") {
        return Some(Motion::Alvo);
    }
    if s.is("Travel") || s.is("Jumping") && text_moves || has(&d, &["dash forward", "or target location", "charge forward", "leap to a target location"]) {
        return Some(Motion::Viagem);
    }
    // "When Ambushing, dash..." só vale saindo da furtividade; o resto do tempo é passo comum.
    if text_moves && !d.contains("ambushing, dash") {
        return Some(Motion::Alvo);
    }
    // Sequências de golpes avançam pela animação, e isso não aparece nos stats: entram sem distância.
    let combo = s.is("Melee") && s.is("PerformsFinalStrike");
    (combo || s.stats.contains_key("melee_conditional_step_distance")).then_some(Motion::Passo)
}

fn slug(s: &str) -> String {
    let mut o = String::new();
    for c in s.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            o.push(c)
        } else if c != '\'' && !o.ends_with('-') {
            o.push('-')
        }
    }
    o.trim_matches('-').to_string()
}

struct Classified<'a> {
    e: &'a Effect,
    edges: Vec<Edge>,
}

fn link(papel: &str, e: &Effect) -> Link {
    let fonte = if e.extra.is_empty() || e.kind == "unico" { e.name.clone() } else { format!("{} [{}]", e.name, e.extra) };
    Link { papel: papel.into(), fonte, tipo: e.kind.clone(), texto: e.text.replace('\n', " ") }
}

/// Peças de equipamento (não joias) em que a família de mod aparece.
fn gear_slots(e: &Effect) -> impl Iterator<Item = &str> {
    e.extra.split(',').filter(|s| !s.is_empty() && !s.contains("jewel"))
}

/// Único de arma só conta se a skill usa aquela arma.
fn wieldable(e: &Effect, s: &Skill) -> bool {
    let arma = match e.extra.as_str() {
        "axe" => "Axe",
        "bow" => return s.weapons.iter().any(|x| x == "Bow"),
        "claw" => "Claw",
        "crossbow" => "Crossbow",
        "dagger" => "Dagger",
        "flail" => "Flail",
        "mace" => "Mace",
        "quiver" => return s.weapons.iter().any(|x| x == "Bow"),
        "sceptre" => "Sceptre",
        "spear" => "Spear",
        "staff" => "Staff",
        "sword" => "Sword",
        "talisman" => "Talisman",
        "wand" => "Wand",
        _ => return true,
    };
    e.kind != "unico" || s.weapons.iter().any(|x| x.contains(arma))
}

fn movement_candidate(s: &Skill, all: &[Classified], sups: &[&Skill]) -> Option<Candidate> {
    let damaging = s.is("Hit") && (s.is("Attack") || s.is("Spell"));
    if s.support || !damaging || s.is("Minion") || s.is("Triggered") {
        return None;
    }
    let m = motion(s)?;
    let by_move = s.stats.contains_key("display_charge_speed_is_move_speed") || s.desc.contains("affected by movement speed instead");
    // Eixo do deslocamento e eixo do dano; o achado é quando são o mesmo.
    let use_axis = if s.is("Attack") { "attack_speed" } else { "cast_speed" };
    let travel_axis = if by_move || m == Motion::Andando { "movement_speed" } else { use_axis };
    let fixed_attack = s.stats.contains_key("attack_speed_cannot_be_modified");
    let damage_axis = if by_move { "movement_speed" } else { use_axis };
    let coupled = travel_axis == damage_axis && m != Motion::Recuo;

    let mut nota = match m {
        Motion::Avanco => 4.5,
        Motion::Viagem => 3.0,
        Motion::Alvo => 2.5,
        Motion::Andando => 3.0,
        Motion::Passo => 0.5,
        Motion::Recuo => 0.0,
    };
    let mut alertas = Vec::new();
    let mut cadeia = Vec::new();
    let mut elos = vec![Link { papel: "skill".into(), fonte: s.name.clone(), tipo: s.origin.clone(), texto: s.desc.replace('\n', " ") }];

    let step = s.stat("melee_conditional_step_distance").unwrap_or(0.0).max(s.stat("moving_melee_conditional_step_distance").unwrap_or(0.0));
    let reach = s.stat("attack_maximum_action_distance_+").unwrap_or(0.0).max(s.stat("base_melee_dash_range").unwrap_or(0.0));
    let dist = match m {
        // O alcance da skill não é o avanço observado no jogo.
        _ if OBSERVED_ADVANCE.contains(&s.name.as_str()) => 0.0,
        Motion::Avanco | Motion::Alvo => step.max(reach),
        Motion::Passo => step,
        _ => 0.0,
    } / 10.0;
    let per_use = dist > 0.0 && travel_axis == use_axis && !s.is("Channel") && s.cooldown.is_none();
    let mut speed_txt = String::new();
    if per_use {
        let (a, b) = (dist * use_rate(s, 0.0), dist * use_rate(s, 1.0));
        nota += (b / WALK_MPS).min(if m == Motion::Alvo { 1.0 } else { 2.5 });
        speed_txt = format!(", até ~{a:.1} m/s, {b:.1} com +100%");
        cadeia.push(format!(
            "até {dist:.1} m por uso × {:.2} usos/s = ~{a:.1} m/s; com +100% de velocidade, ~{b:.1} m/s (andar sem bônus: {WALK_MPS} m/s)",
            use_rate(s, 0.0)
        ));
    }
    if m == Motion::Viagem && travel_axis == use_axis && s.cooldown.is_none() {
        // O alcance do salto é escolhido pelo jogador e não está nos dados: compara só a cadência.
        let (a, b) = (use_rate(s, 0.0), use_rate(s, 1.0));
        nota += (b * 0.5).min(1.5);
        speed_txt = format!(", ~{a:.1} usos/s, {b:.1} com +100%");
    }
    if m == Motion::Andando {
        let f = 1.0 + s.stat("movement_speed_+%_final_while_performing_action").unwrap_or(0.0) / 100.0;
        speed_txt = format!(", anda a {:.0}% da velocidade (~{:.1} m/s sem bônus)", f * 100.0, f * WALK_MPS);
    }
    if coupled {
        nota += 2.0;
        cadeia.insert(0, format!("{travel_axis} → usos por segundo → dano E deslocamento"));
    } else if m != Motion::Recuo {
        cadeia.insert(0, format!("{use_axis} → dano; {travel_axis} → deslocamento (eixos separados)"));
    }
    if by_move {
        if let Some(t) = s.texts.iter().find(|t| t.contains("affected by movement speed")) {
            elos.push(Link { papel: "conversão".into(), fonte: s.name.clone(), tipo: "stat".into(), texto: t.clone() });
        }
        if fixed_attack {
            alertas.push("velocidade de ataque não afeta esta skill".into());
        } else {
            nota -= 1.0;
            alertas.push("o dano sai na colisão/fim: movement speed encurta o trajeto, não multiplica golpes".into());
        }
    }

    // Um botão só?
    let d = s.desc.to_lowercase();
    let mut one_button = true;
    let mut block = |cond: bool, custo: f64, msg: &str, nota: &mut f64| {
        if cond {
            *nota -= custo;
            one_button = false;
            alertas.push(msg.to_string());
        }
    };
    if let Some(c) = s.cooldown {
        block(true, 2.5, &format!("recarga de {c} s limita o uso repetido"), &mut nota);
    }
    block(s.is("RequiresCharges") || d.contains("maximum glory") || has(&d, &["consumes your frenzy charges"]), 2.0, "precisa de carga/Glory para usar", &mut nota);
    block(d.contains("perfect timing"), 1.5, "depende de soltar no tempo certo", &mut nota);
    block(d.contains("channel to") && !d.contains("channel to spin") && !by_move, 1.0, "canaliza antes de se mover", &mut nota);
    block(s.is("ConsumesRage") && s.is("Channel"), 0.5, "gasta Rage para continuar", &mut nota);
    block(m == Motion::Alvo, 0.5, "só se desloca com inimigo como alvo", &mut nota);
    block(m == Motion::Recuo, 1.0, "move para trás", &mut nota);
    if m == Motion::Passo {
        alertas.push(
            if dist > 0.0 { "o passo é condicional (alvo fora do alcance ou andando); confirmar no jogo" } else { "o avanço viria da animação; os dados não trazem distância, confirmar no jogo" }.into(),
        );
    }
    if OBSERVED_ADVANCE.contains(&s.name.as_str()) {
        alertas.push("avanço confirmado no jogo; a distância por golpe ainda não foi medida".into());
    }
    if let Some(t) = s.stat("skill_minimum_use_time_ms") {
        nota -= 0.75;
        alertas.push(format!("tempo mínimo de uso de {:.2} s: velocidade acima disso não ajuda", t / 1000.0));
    }
    if s.stats.contains_key("skill_added_attack_time_by_distance_ms") {
        nota -= 0.5;
        alertas.push("salto mais longo demora mais (tempo somado pela distância)".into());
    }
    if s.origin != "gema" {
        nota -= 0.5;
        alertas.push(if s.origin == "item" { "vem de um item".into() } else { "vem da árvore/ascendência".into() });
    }
    if one_button {
        nota += if m == Motion::Passo { 1.0 } else { 2.0 };
        cadeia.push("um botão: sem recarga, carga ou tempo certo".into());
    }

    // Quem escala o eixo do deslocamento.
    let axes: &[&str] = if travel_axis == "movement_speed" { &["movement_speed"] } else { &[use_axis, "skill_speed"] };
    let mut count: BTreeMap<&str, usize> = BTreeMap::new();
    let mut slots: BTreeSet<&str> = BTreeSet::new();
    let mut asc: BTreeSet<&str> = BTreeSet::new();
    let mut seen: BTreeSet<(&str, String)> = BTreeSet::new();
    let mut indirect = 0usize;
    let mut picked: Vec<(u8, Link)> = Vec::new();
    for c in all.iter().filter(|c| applies(&c.e.text, s) && wieldable(c.e, s)) {
        let Some(ed) = c.edges.iter().find(|e| axes.contains(&e.to)) else { continue };
        // Variantes do mesmo efeito só mudam os números.
        if !seen.insert((&c.e.name, c.e.text.replace(|x: char| x.is_ascii_digit() || "().-".contains(x), ""))) {
            continue;
        }
        *count.entry(c.e.kind.as_str()).or_default() += 1;
        if c.e.kind == "mod" {
            slots.extend(gear_slots(c.e).filter(|x| ["gloves", "boots", "helmet", "body_armour", "amulet", "ring", "belt", "quiver", "weapon"].contains(x)));
        }
        if c.e.kind == "ascendencia" {
            asc.insert(&c.e.extra);
        }
        // Prioridade na lista: escala por outro atributo, ascendência, único, mod, resto.
        let scale = matches!(ed.kind, Kind::ScalesWith | Kind::AppliesAlso | Kind::Converts);
        if scale {
            indirect += 1;
        }
        let pri = match (scale, c.e.kind.as_str()) {
            (true, _) => 0,
            (_, "ascendencia") => 1,
            (_, "unico") => 2,
            (_, "mod") => 3,
            (_, "keystone" | "notavel") => 4,
            _ => 9,
        };
        if pri < 9 {
            let papel = if scale { format!("{} → {}", ed.from, ed.to) } else { format!("+{}", ed.to) };
            picked.push((pri, link(&papel, c.e)));
        }
    }
    picked.sort_by_key(|(p, _)| *p);
    let mut per: HashMap<u8, usize> = HashMap::new();
    for (p, l) in picked {
        let n = per.entry(p).or_default();
        *n += 1;
        if *n <= 5 {
            elos.push(l);
        }
    }
    let direct: usize = count.values().sum();
    nota += ((1.0 + direct as f64).ln() / 2.0).min(2.5) + (indirect as f64 * 0.3).min(0.9) + (slots.len() as f64 * 0.2).min(1.0) + ((1.0 + asc.len() as f64).ln() * 0.4).min(1.0);
    cadeia.push(format!(
        "{travel_axis}: {direct} fontes compatíveis ({}); mods em {}",
        count.iter().map(|(k, n)| format!("{n} {k}")).collect::<Vec<_>>().join(", "),
        if slots.is_empty() { "nenhuma peça".into() } else { slots.iter().copied().collect::<Vec<_>>().join("/") }
    ));
    if !asc.is_empty() {
        cadeia.push(format!("ascendências que escalam: {}", asc.iter().copied().collect::<Vec<_>>().join(", ")));
    }

    // Suportes que ligam movimento/velocidade a dano, e efeitos disparados por skill de viagem.
    let mut n_sup = 0;
    let mut fam: BTreeSet<String> = BTreeSet::new();
    for sup in sups.iter().filter(|x| supports(x, s)) {
        let blob = format!("{} {}", sup.desc, sup.texts.join(" ")).to_lowercase();
        let why = if !blob.contains("reset if you") && has(&blob, &["if you move a sufficient distance", "travel skill", "distance travelled", "attack speed of supported travel"]) {
            "suporte: movimento → dano"
        } else if axes.iter().any(|a| classify(&blob).iter().any(|e| e.to == *a)) && !has(&blob, &["minion", "cost of attack speed"]) {
            "suporte: +velocidade"
        } else {
            continue;
        };
        // Níveis I/II/III do mesmo suporte contam uma vez.
        if fam.insert(sup.name.trim_end_matches([' ', 'I', 'V']).to_string()) {
            n_sup += 1;
            if n_sup <= 6 {
                elos.push(Link { papel: why.into(), fonte: sup.name.clone(), tipo: "suporte".into(), texto: sup.desc.replace('\n', " ") });
            }
        }
    }
    nota += (n_sup as f64 * 0.2).min(1.0);
    if s.is("Travel") {
        for c in all.iter().filter(|c| c.edges.iter().any(|e| e.from == "on_travel") && !foreign_scope(&c.e.text)).take(5) {
            nota += 0.1;
            elos.push(link("ao usar viagem", c.e));
        }
    }
    let extras: Vec<&str> = [("Area", "área"), ("ProjectileNumber", "projéteis")].iter().filter(|(t, _)| s.is(t)).map(|(_, n)| *n).collect();
    nota += extras.len() as f64 * 0.25;
    if !extras.is_empty() {
        cadeia.push(format!("também escala com {}", extras.join(" e ")));
    }

    let desloca = match m {
        Motion::Avanco => "avança batendo",
        Motion::Viagem => "viaja até o ponto",
        Motion::Alvo => "investe no alvo",
        Motion::Passo => "passo a cada golpe",
        Motion::Andando => "anda enquanto bate",
        Motion::Recuo => "recua",
    };
    let armas = if s.weapons.is_empty() { String::new() } else { format!(" ({})", s.weapons.join("/")) };
    Some(Candidate {
        id: slug(&s.name),
        foco: "movimento",
        nota,
        titulo: format!("{}{armas}", s.name),
        resumo: format!("{desloca}; {travel_axis}{}{speed_txt}", if coupled { " → dano+movimento" } else { " → só movimento" }),
        cadeia,
        alertas,
        elos,
    })
}

/// Ligações que valem pela mecânica do jogo, sem texto próprio nos dados.
const PHYSICS: &[(&str, &str)] = &[
    ("attack_speed", "on_hit"), ("cast_speed", "on_hit"), ("skill_speed", "on_hit"),
    ("attack_speed", "on_skill_use"), ("cast_speed", "on_skill_use"), ("skill_speed", "on_skill_use"),
    ("projectiles", "on_hit"), ("area", "on_hit"), ("crit_chance", "on_crit"), ("on_hit", "on_crit"),
    ("on_hit", "on_kill"), ("explosion", "on_kill"), ("triggered_skill", "on_hit"), ("movement_speed", "on_kill"),
    ("onslaught", "skill_speed"), ("onslaught", "movement_speed"), ("tailwind", "skill_speed"),
    ("cooldown_recovery", "triggered_skill"),
];

fn loops(all: &[Classified]) -> Vec<Candidate> {
    // Só arestas do próprio personagem; dano, vida e defesas não realimentam nada.
    const SINKS: &[&str] = &["damage", "life", "mana", "armour", "evasion", "energy_shield", "spirit", "duration", "crit_damage", "fonte"];
    let mut data: BTreeMap<(&str, &str), Vec<&Effect>> = BTreeMap::new();
    for c in all.iter().filter(|c| !foreign_scope(&c.e.text)) {
        for e in &c.edges {
            if e.kind != Kind::Grants && !SINKS.contains(&e.from) && !SINKS.contains(&e.to) {
                data.entry((e.from, e.to)).or_default().push(c.e);
            }
        }
    }
    let mut adj: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (a, b) in data.keys().copied().chain(PHYSICS.iter().copied()) {
        adj.entry(a).or_default().insert(b);
    }
    // Ciclos simples de até 4 nós, contados uma vez (começam no menor nó).
    fn walk<'a>(adj: &BTreeMap<&'a str, BTreeSet<&'a str>>, path: &mut Vec<&'a str>, out: &mut Vec<Vec<&'a str>>) {
        let last = path[path.len() - 1];
        for n in adj.get(last).into_iter().flatten() {
            if *n == path[0] && path.len() > 1 {
                out.push(path.clone());
            } else if *n > path[0] && !path.contains(n) && path.len() < 4 {
                path.push(n);
                walk(adj, path, out);
                path.pop();
            }
        }
    }
    let mut cycles = Vec::new();
    for a in adj.keys() {
        walk(&adj, &mut vec![a], &mut cycles);
    }
    let gear: BTreeSet<&str> =
        all.iter().filter(|c| c.e.kind == "mod" && gear_slots(c.e).count() >= 2).flat_map(|c| c.edges.iter().filter(|e| e.kind == Kind::Grants).map(|e| e.to)).collect();
    let mut out = Vec::new();
    for cy in cycles {
        let pairs: Vec<(&str, &str)> = (0..cy.len()).map(|i| (cy[i], cy[(i + 1) % cy.len()])).collect();
        let sourced: Vec<_> = pairs.iter().filter_map(|p| data.get(p).map(|v| (*p, v))).collect();
        if sourced.is_empty() {
            continue;
        }
        let speed = cy.iter().any(|n| ["attack_speed", "skill_speed", "cast_speed"].contains(n));
        let moves = cy.iter().any(|n| ["movement_speed", "skill_speed"].contains(n));
        let n_gear = cy.iter().filter(|n| gear.contains(*n)).count();
        // A média por elo evita premiar ciclos longos; o elo mais fraco pesa.
        let logs: Vec<f64> = sourced.iter().map(|(_, v)| (1.0 + v.len() as f64).ln()).collect();
        let nota = logs.iter().sum::<f64>() / logs.len() as f64 + logs.iter().copied().fold(f64::MAX, f64::min)
            + if speed { 1.0 } else { 0.0 }
            + if moves { 1.0 } else { 0.0 }
            + n_gear as f64 * 0.5
            + if cy.contains(&"explosion") { 1.0 } else { 0.0 }
            - if cy.contains(&"triggered_skill") { 1.0 } else { 0.0 }
            + if sourced.iter().any(|(_, v)| v.iter().any(|e| e.kind == "ascendencia")) { 0.5 } else { 0.0 }
            - (cy.len() as f64 - 2.0) * 0.6;
        let mut elos = Vec::new();
        for ((a, b), v) in &sourced {
            let mut v = v.to_vec();
            v.sort_by_key(|e| match e.kind.as_str() {
                "ascendencia" => 0,
                "keystone" => 1,
                "unico" => 2,
                "suporte" => 3,
                "skill" => 4,
                "notavel" => 5,
                "mod" => 6,
                _ => 7,
            });
            v.dedup_by(|x, y| x.name == y.name);
            elos.extend(v.iter().take(6).map(|e| link(&format!("{a} → {b}"), e)));
        }
        let cadeia = pairs
            .iter()
            .map(|p| match data.get(p) {
                Some(v) => format!("{} → {}: {} fontes", p.0, p.1, v.len()),
                None => format!("{} → {}: mecânica do jogo", p.0, p.1),
            })
            .collect();
        let mut alertas = vec!["as fontes podem não caber na mesma build (arma, classe, condição)".to_string()];
        if cy.contains(&"triggered_skill") {
            alertas.push("skills disparadas em geral não disparam outras: confirmar que o laço fecha".into());
        }
        let mut nodes: Vec<&str> = cy.clone();
        nodes.push(cy[0]);
        out.push(Candidate {
            id: format!("laco-{}", cy.join("-").replace("on_", "").replace('_', "")),
            foco: "gatilho",
            nota,
            titulo: format!("Laço {}", nodes.join(" → ")),
            resumo: format!("{} fontes no elo mais fraco", sourced.iter().map(|(_, v)| v.len()).min().unwrap_or(0)),
            cadeia,
            alertas,
            elos,
        });
    }
    out
}

/// Classifica o corpus e devolve os candidatos, do melhor para o pior dentro de cada foco.
pub fn mine(c: &Corpus) -> Mined {
    // Skills e suportes também entram no grafo, um texto por efeito.
    let mut effects = c.effects.clone();
    for s in &c.skills {
        let kind = if s.support { "suporte" } else { "skill" };
        for t in std::iter::once(&s.desc).chain(&s.texts).filter(|t| !t.is_empty()) {
            effects.push(Effect { kind: kind.into(), name: s.name.clone(), text: t.clone(), extra: String::new() });
        }
    }
    let all: Vec<Classified> = effects.iter().map(|e| Classified { e, edges: classify(&e.text) }).collect();
    let mut by_kind = BTreeMap::new();
    for e in all.iter().flat_map(|c| &c.edges) {
        *by_kind.entry(format!("{:?}", e.kind)).or_insert(0) += 1;
    }
    // Para escalar uma skill valem só passivas e itens; os suportes são tratados à parte.
    let (passive, _): (Vec<_>, Vec<_>) = all.iter().partition::<Vec<_>, _>(|c| c.e.kind != "skill" && c.e.kind != "suporte");
    let passive: Vec<Classified> = passive.into_iter().map(|c| Classified { e: c.e, edges: c.edges.clone() }).collect();
    let sups: Vec<&Skill> = c.skills.iter().filter(|s| s.support).collect();

    let mut best: BTreeMap<String, Candidate> = BTreeMap::new();
    for cand in c.skills.iter().filter_map(|s| movement_candidate(s, &passive, &sups)) {
        if best.get(&cand.id).is_none_or(|b| b.nota < cand.nota) {
            best.insert(cand.id.clone(), cand);
        }
    }
    let mut candidates: Vec<Candidate> = best.into_values().chain(loops(&all)).collect();
    // As duas notas têm escalas diferentes: normaliza cada foco em 0–100.
    for foco in ["movimento", "gatilho"] {
        let max = candidates.iter().filter(|c| c.foco == foco).map(|c| c.nota).fold(0.1, f64::max);
        for c in candidates.iter_mut().filter(|c| c.foco == foco) {
            c.nota = (c.nota / max * 100.0).max(0.0).round();
        }
    }
    candidates.sort_by(|a, b| b.nota.total_cmp(&a.nota).then_with(|| a.id.cmp(&b.id)));
    Mined {
        skills: c.skills.iter().filter(|s| !s.support).count(),
        supports: sups.len(),
        effects: effects.len(),
        edges: by_kind.values().sum(),
        by_kind,
        candidates,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn has_edge(t: &str, from: &str, to: &str, kind: Kind) -> bool {
        classify(t).iter().any(|e| e.from == from && e.to == to && e.kind == kind)
    }

    #[test]
    fn escala_por_atributo() {
        assert!(has_edge("1% increased Attack Speed per 20 Dexterity, up to a maximum of 12%", "dexterity", "attack_speed", Kind::ScalesWith));
        assert!(has_edge("1% more Attack Speed per 75 Item Evasion on Equipped Armour Items", "evasion", "attack_speed", Kind::ScalesWith));
        assert!(has_edge("2% increased Attack Speed with Swords per Enemy killed Recently, up to a maximum of 20%", "on_kill", "attack_speed", Kind::Triggers));
        // "per second" não é escala
        assert!(has_edge("Gain 5 Rage per second", "fonte", "rage", Kind::Grants));
    }

    #[test]
    fn conversao() {
        assert!(has_edge("Increases and Reductions to Projectile Speed also apply to Damage with Bows", "projectile_speed", "damage", Kind::AppliesAlso));
        assert!(has_edge("+30% of Armour also applies to Fire Damage", "armour", "damage", Kind::AppliesAlso));
        assert!(has_edge("The speed of this Skill is affected by movement speed instead of Attack speed.", "movement_speed", "use_rate", Kind::Converts));
    }

    #[test]
    fn gatilhos() {
        assert!(has_edge("50% chance to gain Onslaught on Killing Blow with Axes", "on_kill", "onslaught", Kind::Triggers));
        assert!(has_edge("Gain Tailwind on Skill use", "on_skill_use", "tailwind", Kind::Triggers));
        assert!(has_edge("Enemies you kill have a 10% chance to explode", "on_kill", "explosion", Kind::Triggers));
        assert!(has_edge("25% chance on Killing Blow to Trigger a Skill", "on_kill", "triggered_skill", Kind::Triggers));
    }

    #[test]
    fn negativos_nao_viram_bonus() {
        assert!(classify("10% reduced Attack Speed").is_empty());
        assert!(has_edge("10% increased Attack Speed", "fonte", "attack_speed", Kind::Grants));
        assert!(foreign_scope("Minions have 10% increased Attack Speed"));
        assert!(!foreign_scope("Increases and Reductions to Companion Damage also apply to you"));
    }

    #[test]
    fn deslocamento() {
        for t in ["Dash to an enemy and Strike them.", "Advance while hitting enemies around you", "Leap into the air and plunge your Spear", "Charge forward, cracking the earth"] {
            assert!(moves_player(t), "{t}");
            assert!(has_edge(t, "skill_use", "travel", Kind::MovesPlayer));
        }
        assert!(!moves_player("Fire a slow-moving Projectile that moves through enemies."));
    }

    #[test]
    fn expressao_de_tipos() {
        let s = Skill { types: vec!["Attack".into(), "Melee".into()], ..Default::default() };
        let e = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert!(type_expr(&e(&["Attack", "Melee", "AND"]), &s));
        assert!(!type_expr(&e(&["Attack", "Bow", "AND"]), &s));
        assert!(type_expr(&e(&["Spell", "NOT"]), &s));
        assert!(!type_expr(&[], &s));
    }

    #[test]
    fn taxa_de_uso() {
        let mut s = Skill { speed_mult: 0.0, ..Default::default() };
        assert!((use_rate(&s, 1.0) / use_rate(&s, 0.0) - 2.0).abs() < 1e-9);
        s.stats.insert("skill_minimum_use_time_ms".into(), 1000.0);
        assert!((use_rate(&s, 1.0) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn tipo_de_deslocamento() {
        let s = |desc: &str, types: &[&str]| Skill { desc: desc.into(), types: types.iter().map(|t| t.to_string()).collect(), ..Default::default() };
        assert_eq!(motion(&s("Advance while hitting enemies around you.", &["Attack"])), Some(Motion::Avanco));
        assert_eq!(motion(&s("Dash to your target and gut them.", &["Attack", "Travel"])), Some(Motion::Alvo));
        assert_eq!(motion(&s("Leap forward and Slam the ground.", &["Attack", "Travel", "Jumping"])), Some(Motion::Viagem));
        assert_eq!(motion(&s("Leap backwards, firing an icy arrow.", &["Attack", "Jumping"])), Some(Motion::Recuo));
        assert_eq!(motion(&s("Fire an arrow.", &["Attack"])), None);
        let flurry = Skill { name: "Tempest Flurry".into(), ..Default::default() };
        assert_eq!(motion(&flurry), Some(Motion::Avanco));
    }

    #[test]
    fn arma_errada_nao_conta() {
        let s = Skill { types: vec!["Attack".into(), "Melee".into()], weapons: vec!["Staff".into()], ..Default::default() };
        assert!(applies("5% increased Attack Speed with Quarterstaves", &s));
        assert!(!applies("5% increased Attack Speed with Bows", &s));
        assert!(applies("5% increased Attack Speed", &s));
    }
}
