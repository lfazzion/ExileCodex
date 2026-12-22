//! Benchmark determinístico de força de build.
//!
//! Objetivo: ranquear builds com as mesmas regras. A aba Configuration de uma build do PoB é
//! escolhida pelo jogador ("inimigo chocado", "vida sempre cheia", cargas, buffs, modificadores
//! personalizados) e infla o número que aparece em sites e exportações. Aqui toda build é carregada,
//! o conjunto de configuração é DESCARTADO (recriado com os padrões do PoB) e só então se aplica o
//! perfil abaixo; itens, árvore e gemas continuam sendo os da build.
//!
//! O cálculo é do PoB (determinístico): a mesma build com o mesmo perfil dá sempre a mesma saída.
//! O Lua (`exc.bench` em `lua/exc.lua`) só aplica os perfis daqui e lê números; pontuação,
//! percentis e avisos ficam neste arquivo.

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Info, codec, install};

// ---------------------------------------------------------------------------------------------
// Perfis (a configuração forçada)

/// Perfil de inimigo. `input` são variáveis de `ConfigOptions.lua` do PoB, gravadas sobre os padrões.
#[derive(Debug, Clone)]
pub struct ProfileDef {
    pub name: &'static str,
    pub label: &'static str,
    pub input: Vec<(&'static str, Value)>,
}

impl ProfileDef {
    /// Forma que o Lua recebe: `{ name = ..., input = { var = valor } }`.
    pub fn to_lua_json(&self) -> Value {
        let input: serde_json::Map<String, Value> = self.input.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
        json!({"name": self.name, "input": input})
    }

    /// "enemyIsBoss=Pinnacle enemyLevel=82"
    pub fn describe(&self) -> String {
        self.input
            .iter()
            .map(|(k, v)| match v {
                Value::String(s) => format!("{k}={s}"),
                v => format!("{k}={v}"),
            })
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Chefe pinnacle (preset do PoB). Nível 82: padrão e mínimo do PoB para pinnacle na 1.0
/// (resistências 50%, penetração, armadura e dano de chefe vêm do preset).
pub fn pinnacle() -> ProfileDef {
    ProfileDef {
        name: "pinnacle",
        label: "chefe pinnacle (preset Guardian/Pinnacle do PoB), nível 82",
        input: vec![("enemyIsBoss", json!("Pinnacle")), ("enemyLevel", json!(82))],
    }
}

/// Monstro raro típico de mapa: nível de área 79, sem modificadores de mapa. O PoB não tem seletor
/// de raridade: "não é chefe" usa as tabelas de monstro normal do nível; "raro" só liga abate (cull).
pub fn mapping() -> ProfileDef {
    ProfileDef {
        name: "mapping",
        label: "monstro raro de mapa, nível de área 79, sem mods de mapa",
        input: vec![("enemyIsBoss", json!("None")), ("enemyLevel", json!(79)), ("conditionEnemyRareOrUnique", json!(true))],
    }
}

pub fn profile(name: &str) -> Option<ProfileDef> {
    match name {
        "pinnacle" => Some(pinnacle()),
        "mapping" => Some(mapping()),
        _ => None,
    }
}

/// `pinnacle`, `mapping` ou `both`.
pub fn profiles_for(perfil: &str) -> Result<Vec<ProfileDef>> {
    match perfil.trim().to_lowercase().as_str() {
        "pinnacle" => Ok(vec![pinnacle()]),
        "mapping" => Ok(vec![mapping()]),
        "both" | "ambos" => Ok(vec![pinnacle(), mapping()]),
        o => bail!("perfil '{o}' desconhecido (use pinnacle, mapping ou both)"),
    }
}

/// O que é descartado antes de aplicar o perfil.
pub const RESET_NOTE: &str = "aba Configuration da build descartada e recriada com os padrões do PoB: condições do inimigo \
    (chocado, congelado, vida cheia...), buffs, cargas, 'sempre com vida cheia/baixa', stacks/estágios de habilidade e \
    modificadores personalizados do jogador removidos";

/// O que fica nos padrões do PoB (não é forçado por nós, mas é fixo e igual para todas as builds).
pub const KEPT_DEFAULTS: &[&str] = &[
    "penalidade de resistência elemental = Endgame (-60%) [resistancePenalty]",
    "cargas de poder/frenesi/resistência desligadas (só as que a própria build gera)",
    "nenhum buff, flask, ailment ou condição manual ligados",
    "itens, árvore, gemas, habilidade principal e grupos do Full DPS: os da build",
];

// ---------------------------------------------------------------------------------------------
// Saída crua do PoB

/// O que `exc.bench` devolve.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RawBench {
    pub info: Info,
    /// Entradas da Configuration da build que foram descartadas ("chave=valor").
    #[serde(default)]
    pub overrides: Vec<String>,
    #[serde(default)]
    pub unsupported_items: u32,
    #[serde(default)]
    pub unsupported_nodes: u32,
    #[serde(default)]
    pub unsupported_names: Vec<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
    /// perfil -> estatísticas cruas do PoB
    pub profiles: BTreeMap<String, BTreeMap<String, f64>>,
}

// ---------------------------------------------------------------------------------------------
// Métricas

#[derive(Debug, Clone, Serialize)]
pub struct MaxHit {
    pub physical: f64,
    pub fire: f64,
    pub cold: f64,
    pub lightning: f64,
    pub chaos: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Res {
    pub fire: f64,
    pub cold: f64,
    pub lightning: f64,
    pub chaos: f64,
    /// Fogo, gelo e raio no máximo.
    pub elemental_capped: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Metrics {
    /// DPS usado na pontuação: o maior entre Full DPS, DPS combinado e DPS de acerto da habilidade principal.
    pub dps: f64,
    /// Habilidade principal: DPS combinado (acerto + dano ao longo do tempo).
    pub main_dps: f64,
    pub full_dps: f64,
    pub hit_dps: f64,
    pub dot_dps: f64,
    pub minion_dps: f64,
    pub avg_hit: f64,
    pub speed: f64,
    pub crit_chance: f64,
    pub ehp: f64,
    pub max_hit: MaxHit,
    /// O menor dos cinco tipos: o ponto fraco da build.
    pub min_max_hit: f64,
    pub life: f64,
    pub energy_shield: f64,
    pub mana: f64,
    pub spirit: f64,
    pub res: Res,
    pub armour: f64,
    pub evasion: f64,
    pub evade_chance: f64,
    pub block: f64,
    pub spell_block: f64,
    /// Velocidade de movimento efetiva, em % acima do base.
    pub move_pct: f64,
}

impl Metrics {
    pub fn from_stats(s: &BTreeMap<String, f64>) -> Metrics {
        let g = |k: &str| s.get(k).copied().unwrap_or(0.0);
        let main = g("CombinedDPS").max(g("TotalDPS"));
        let full = g("FullDPS");
        let minion = g("Minion_CombinedDPS").max(g("Minion_TotalDPS"));
        let mut dps = main.max(full);
        let mut hit = g("TotalDPS");
        let mut dot = (g("CombinedDPS") - g("TotalDPS")).max(g("FullDotDPS")).max(g("TotalDotDPS")).max(0.0);
        if dps <= 0.0 && minion > 0.0 {
            // Habilidade de minion: o dano está no minion (o PoB calcula por minion, com a build do jogador).
            dps = minion;
            dot = (g("Minion_CombinedDPS") - g("Minion_TotalDPS")).max(g("Minion_TotalDot")).max(0.0).min(dps);
            hit = dps - dot;
        }
        let max_hit = MaxHit {
            physical: g("PhysicalMaximumHitTaken"),
            fire: g("FireMaximumHitTaken"),
            cold: g("ColdMaximumHitTaken"),
            lightning: g("LightningMaximumHitTaken"),
            chaos: g("ChaosMaximumHitTaken"),
        };
        let min_max_hit = [max_hit.physical, max_hit.fire, max_hit.cold, max_hit.lightning, max_hit.chaos]
            .into_iter()
            .filter(|v| *v > 0.0)
            .fold(f64::INFINITY, f64::min);
        let capped = |k: &str| s.get(k).is_some_and(|v| *v <= 0.0);
        let mov = g("EffectiveMovementSpeedMod");
        Metrics {
            dps,
            main_dps: main,
            full_dps: full,
            hit_dps: hit,
            dot_dps: dot,
            minion_dps: minion,
            avg_hit: g("AverageDamage"),
            speed: g("Speed"),
            crit_chance: g("CritChance"),
            ehp: g("TotalEHP"),
            max_hit,
            min_max_hit: if min_max_hit.is_finite() { min_max_hit } else { 0.0 },
            life: g("Life"),
            energy_shield: g("EnergyShield"),
            mana: g("Mana"),
            spirit: g("Spirit"),
            res: Res {
                fire: g("FireResist"),
                cold: g("ColdResist"),
                lightning: g("LightningResist"),
                chaos: g("ChaosResist"),
                elemental_capped: capped("MissingFireResist") && capped("MissingColdResist") && capped("MissingLightningResist"),
            },
            armour: g("Armour"),
            evasion: g("Evasion"),
            evade_chance: g("EvadeChance"),
            block: g("BlockChance"),
            spell_block: g("SpellBlockChance"),
            move_pct: if mov > 0.0 { (mov - 1.0) * 100.0 } else { 0.0 },
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Índice de clear (velocidade de limpar mapa) — ESTIMATIVA
//
// O PoB não simula mapa. Este índice é um proxy determinístico montado só com saídas do PoB, com
// constantes explícitas para recalibrar depois com tempos reais de mapa:
//
//   vida_n    = monsterLifeTable[nível] x mapLevelLifeMult[nível]   (Data/Misc.lua do PoB; nível do perfil)
//   vida_m    = vida_n x CLEAR_MAGIC_LIFE_MULT                        (mágico; o PoB não traz o multiplicador)
//   dano_uso  = AverageDamage + DoT de um uso por CLEAR_DOT_WINDOW s (TotalDot + Ignite + Bleed + Poison)
//   abate     = W_N x min(1, dano_uso/vida_n) + W_M x min(1, dano_uso/vida_m)     ("one-shot ratio", 0..1)
//   impactos  = projéteis: (1 + (n-1) x PROJ_EFF) x (1 + (encadeia + bifurca + divide + min(perfura, PIERCE_CAP)) x HIT_EFF)
//               sem projétil: 1 + encadeia x HIT_EFF
//   por_imp   = área ? 1 + DENSIDADE x pi x r² (r em m = AreaOfEffectRadius/10; sem raio nos dados: DEFAULT_RADIUS_M) : 1
//   cobertura = min(impactos x por_imp, TARGET_CAP) x (1 + EXPLODE_BONUS x chance_explosão x abate_normal)
//   usos/s    = Speed (ataques ou conjurações por segundo)
//   abates/s  = abate x cobertura x usos/s
//   mov       = EffectiveMovementSpeedMod x (1 + MOVE_SKILL_BONUS se há habilidade de movimento)
//   tempo     = MAP_WALK_S / mov + MAP_MONSTERS / abates/s           (segundos por mapa)
//   clear     = 3600 / tempo                                          (mapas por hora, estimados)
pub const CLEAR_MAGIC_LIFE_MULT: f64 = 2.0;
pub const CLEAR_W_NORMAL: f64 = 0.7;
pub const CLEAR_W_MAGIC: f64 = 0.3;
pub const CLEAR_DOT_WINDOW: f64 = 1.0;
/// Monstros por m² num pacote.
pub const CLEAR_DENSITY: f64 = 0.15;
/// Projéteis extras: fração que acerta alvos novos.
pub const CLEAR_PROJ_EFF: f64 = 0.5;
/// Encadear/perfurar/bifurcar/dividir: fração dos alvos extras que existem de fato.
pub const CLEAR_HIT_EFF: f64 = 0.6;
pub const CLEAR_PIERCE_CAP: f64 = 3.0;
/// Alvos por uso, no máximo (tamanho de pacote).
pub const CLEAR_TARGET_CAP: f64 = 15.0;
pub const CLEAR_EXPLODE_BONUS: f64 = 0.5;
/// Raio assumido (m) para habilidade de área sem raio nos dados do PoB (ex. golpes corpo a corpo).
pub const CLEAR_DEFAULT_RADIUS_M: f64 = 1.5;
pub const CLEAR_MOVE_SKILL_BONUS: f64 = 0.15;
/// Tempo de caminhada de um mapa a 100% de velocidade, sem parar para matar.
pub const CLEAR_MAP_WALK_S: f64 = 150.0;
/// Monstros que precisam morrer num mapa.
pub const CLEAR_MAP_MONSTERS: f64 = 400.0;
/// Referência (50 pontos) do índice quando o conjunto é pequeno, em mapas/h.
pub const REF_CLEAR: f64 = 10.0;
pub const CLEAR_FORMULA: &str = "clear = 3600 / (150 s / mov + 400 monstros / (abate x cobertura x usos/s)); estimativa";

#[derive(Debug, Clone, Serialize)]
pub struct Clear {
    /// Mapas por hora estimados.
    pub value: f64,
    pub kills_per_s: f64,
    pub one_shot: f64,
    pub kill_normal: f64,
    pub kill_magic: f64,
    pub damage_per_use: f64,
    pub monster_life: f64,
    pub enemy_level: f64,
    pub coverage: f64,
    pub radius_m: f64,
    pub projectiles: f64,
    pub uses_per_s: f64,
    pub move_mult: f64,
    pub movement_skill: bool,
    pub notes: Vec<String>,
}

impl Clear {
    pub fn from_stats(s: &BTreeMap<String, f64>) -> Clear {
        let g = |k: &str| s.get(k).copied().unwrap_or(0.0);
        let mut notes = Vec::new();
        let minion = g("Clear_minion") > 0.0 && g("CombinedDPS").max(g("TotalDPS")) <= 0.0;
        let (avg, speed, dot) = if minion {
            notes.push("minion: geometria do ataque do minion não modelada (cobertura 1)".to_string());
            let dot = (g("Minion_CombinedDPS") - g("Minion_TotalDPS")).max(g("Minion_TotalDot")).max(0.0);
            (g("Minion_AverageDamage"), g("Minion_Speed"), dot)
        } else {
            (g("AverageDamage"), g("Speed"), g("TotalDot").max(0.0) + g("IgniteDPS") + g("BleedDPS") + g("PoisonDPS"))
        };
        let uses = if speed > 0.0 { speed } else { 1.0 };
        let dmg = avg + dot * CLEAR_DOT_WINDOW;
        let life_n = g("Clear_monster_life");
        let life_m = life_n * CLEAR_MAGIC_LIFE_MULT;
        let frac = |life: f64| if life > 0.0 { (dmg / life).min(1.0) } else { 0.0 };
        let (kn, km) = (frac(life_n), frac(life_m));
        let one_shot = CLEAR_W_NORMAL * kn + CLEAR_W_MAGIC * km;
        let mut radius_m = g("Clear_AreaOfEffectRadius") / 10.0;
        if radius_m <= 0.0 && g("Clear_area") > 0.0 && g("Clear_radius_default") > 0.0 {
            radius_m = CLEAR_DEFAULT_RADIUS_M;
            notes.push(format!("raio de área ausente nos dados do PoB: assumido {CLEAR_DEFAULT_RADIUS_M} m"));
        }
        let projectiles = if g("Clear_projectile") > 0.0 { g("Clear_ProjectileCount").max(1.0) } else { 0.0 };
        let extra = g("Clear_ChainMax") + g("Clear_ForkCountMax") + g("Clear_SplitCount") + g("Clear_PierceCount").min(CLEAR_PIERCE_CAP);
        let impacts = if projectiles > 0.0 {
            (1.0 + (projectiles - 1.0) * CLEAR_PROJ_EFF) * (1.0 + extra * CLEAR_HIT_EFF)
        } else {
            1.0 + g("Clear_ChainMax") * CLEAR_HIT_EFF
        };
        let per_impact = if g("Clear_area") > 0.0 && radius_m > 0.0 { 1.0 + CLEAR_DENSITY * std::f64::consts::PI * radius_m * radius_m } else { 1.0 };
        let mut coverage = if minion { 1.0 } else { (impacts * per_impact).min(CLEAR_TARGET_CAP) };
        coverage *= 1.0 + CLEAR_EXPLODE_BONUS * (g("Clear_explode") / 100.0) * kn;
        let kills = one_shot * coverage * uses;
        let mov = s.get("EffectiveMovementSpeedMod").copied().filter(|v| *v > 0.0).unwrap_or(1.0);
        let mover = g("Clear_movement_skill") > 0.0;
        let move_mult = mov * if mover { 1.0 + CLEAR_MOVE_SKILL_BONUS } else { 1.0 };
        let t = CLEAR_MAP_WALK_S / move_mult + if kills > 0.0 { CLEAR_MAP_MONSTERS / kills } else { f64::INFINITY };
        if life_n <= 0.0 {
            notes.push("vida de monstro indisponível".to_string());
        }
        if !mover {
            notes.push("sem habilidade de movimento".to_string());
        }
        Clear {
            value: if t.is_finite() && t > 0.0 { 3600.0 / t } else { 0.0 },
            kills_per_s: kills,
            one_shot,
            kill_normal: kn,
            kill_magic: km,
            damage_per_use: dmg,
            monster_life: life_n,
            enemy_level: g("Clear_enemy_level"),
            coverage,
            radius_m,
            projectiles,
            uses_per_s: uses,
            move_mult,
            movement_skill: mover,
            notes,
        }
    }
}

/// Critério de ordenação do ranking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    /// Pontuação de força (DPS x resistência).
    Forca,
    /// Índice de clear (mapas/h estimados).
    Clear,
    /// Média geométrica de força e clear (0..100 cada).
    Ambos,
}

impl Order {
    pub fn parse(s: &str) -> Result<Order> {
        match s.trim().to_lowercase().as_str() {
            "forca" | "força" | "strength" => Ok(Order::Forca),
            "clear" => Ok(Order::Clear),
            "ambos" | "both" => Ok(Order::Ambos),
            o => bail!("ordenação '{o}' desconhecida (use forca, clear ou ambos)"),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Pontuação

/// Abaixo disto de builds, não há conjunto para comparar: usa valores de referência fixos.
pub const MIN_SET: usize = 5;
/// Valores de referência (meio da escala: a métrica vale 50 pontos). Calibração inicial; ajustar com dados reais.
pub const REF_DPS: f64 = 1_000_000.0;
pub const REF_EHP: f64 = 20_000.0;
pub const REF_MIN_HIT: f64 = 5_000.0;
pub const REF_MOVE: f64 = 30.0;
/// Peso do desempate por velocidade de movimento (pontos somados ao score, no máximo).
pub const MOVE_WEIGHT: f64 = 2.0;

#[derive(Debug, Clone, Serialize)]
pub struct Score {
    /// Média geométrica de DPS e resistência (0 a 100) mais o desempate de movimento.
    pub value: f64,
    pub dps_pct: f64,
    pub ehp_pct: f64,
    pub min_hit_pct: f64,
    /// Média geométrica de EHP e menor golpe máximo.
    pub tough_pct: f64,
    pub move_pct: f64,
    /// Índice de clear normalizado (0 a 100; percentil ou referência REF_CLEAR).
    pub clear_pct: f64,
    /// Média geométrica de força (value) e clear_pct: a chave de `--ordenar ambos`.
    pub both: f64,
    /// `percentil` (conjunto com 5+ builds) ou `referencia` (valores fixos).
    pub mode: &'static str,
}

/// Percentil de `v` em `all` (0 a 100), com empate valendo meio: nunca zero, para a média geométrica não zerar.
pub fn percentile(all: &[f64], v: f64) -> f64 {
    let n = all.len() as f64;
    if n == 0.0 {
        return 0.0;
    }
    let below = all.iter().filter(|x| **x < v).count() as f64;
    let equal = all.iter().filter(|x| **x == v).count() as f64;
    100.0 * (below + 0.5 * equal) / n
}

/// Escala fixa 0..100: `half` vale 50, tende a 100 (v/(v+half)).
pub fn reference(v: f64, half: f64) -> f64 {
    let v = v.max(0.0);
    100.0 * v / (v + half)
}

/// `score = sqrt(p_dps * sqrt(p_ehp * p_minhit)) + 2% * p_mov`.
pub fn combine(dps: f64, ehp: f64, min_hit: f64, mov: f64) -> (f64, f64) {
    let tough = (ehp * min_hit).sqrt();
    ((dps * tough).sqrt() + MOVE_WEIGHT * mov / 100.0, tough)
}

#[derive(Debug, Clone, Serialize)]
pub struct BenchBuild {
    pub rank: usize,
    pub label: String,
    pub info: Info,
    pub score: Score,
    /// perfil -> métricas
    /// Índice de clear (perfil mapping; sem ele, o perfil principal). Estimativa.
    pub clear: Option<Clear>,
    pub profiles: BTreeMap<String, Metrics>,
    /// Entradas da Configuration da build que foram descartadas.
    pub config_overridden: Vec<String>,
    pub unsupported_items: u32,
    pub unsupported_nodes: u32,
    pub warnings: Vec<String>,
}

impl BenchBuild {
    pub fn from_raw(label: &str, raw: RawBench) -> BenchBuild {
        let profiles: BTreeMap<String, Metrics> = raw.profiles.iter().map(|(k, v)| (k.clone(), Metrics::from_stats(v))).collect();
        let clear = raw.profiles.get("mapping").or_else(|| raw.profiles.get("pinnacle")).or_else(|| raw.profiles.values().next()).map(Clear::from_stats);
        let mut warnings = raw.warnings.clone();
        if !raw.overrides.is_empty() {
            let shown: Vec<&str> = raw.overrides.iter().take(8).map(String::as_str).collect();
            let more = if raw.overrides.len() > 8 { format!(" (+{})", raw.overrides.len() - 8) } else { String::new() };
            warnings.push(format!("config do jogador descartada ({}): {}{}", raw.overrides.len(), shown.join(", "), more));
        }
        if raw.unsupported_items + raw.unsupported_nodes > 0 {
            warnings.push(format!(
                "mods que o PoB não suporta: {} em itens, {} nós da árvore ({})",
                raw.unsupported_items,
                raw.unsupported_nodes,
                raw.unsupported_names.join("; ")
            ));
        }
        if let Some(p) = profiles.get("pinnacle").or_else(|| profiles.values().next()) {
            if p.dps <= 0.0 {
                warnings.push("DPS zero: a habilidade principal não causa dano calculável".into());
            }
            if p.main_dps > 0.0 && p.full_dps > p.main_dps * 1.05 {
                warnings.push(format!(
                    "DPS soma efeitos secundários da habilidade ({:.0} de {:.0}), que o PoB supõe em ritmo máximo",
                    p.full_dps - p.main_dps,
                    p.full_dps
                ));
            }
            if !p.res.elemental_capped {
                warnings.push(format!("resistência elemental abaixo do máximo ({}/{}/{})", p.res.fire, p.res.cold, p.res.lightning));
            }
        }
        BenchBuild {
            rank: 0,
            label: label.to_string(),
            info: raw.info,
            score: Score { value: 0.0, dps_pct: 0.0, ehp_pct: 0.0, min_hit_pct: 0.0, tough_pct: 0.0, move_pct: 0.0, clear_pct: 0.0, both: 0.0, mode: "referencia" },
            clear,
            profiles,
            config_overridden: raw.overrides,
            unsupported_items: raw.unsupported_items,
            unsupported_nodes: raw.unsupported_nodes,
            warnings,
        }
    }

    /// Perfil que decide a pontuação: pinnacle, ou o único calculado.
    pub fn primary(&self) -> Option<&Metrics> {
        self.profiles.get("pinnacle").or_else(|| self.profiles.values().next())
    }
}

/// Pontua e ordena (maior primeiro; empate pelo rótulo, depois pela ordem de entrada). Devolve o modo usado.
pub fn rank(builds: &mut Vec<BenchBuild>) -> &'static str {
    rank_by(builds, Order::Forca)
}

/// Como `rank`, com a chave de ordenação escolhida (força, clear ou os dois).
pub fn rank_by(builds: &mut Vec<BenchBuild>, order: Order) -> &'static str {
    let n = builds.len();
    let pct_mode = n >= MIN_SET;
    let col = |f: &dyn Fn(&Metrics) -> f64| -> Vec<f64> { builds.iter().map(|b| b.primary().map(f).unwrap_or(0.0)).collect() };
    let (dps, ehp, mh, mv) = (col(&|m| m.dps), col(&|m| m.ehp), col(&|m| m.min_max_hit), col(&|m| m.move_pct.max(0.0)));
    let cl: Vec<f64> = builds.iter().map(|b| b.clear.as_ref().map(|c| c.value).unwrap_or(0.0)).collect();
    for (i, b) in builds.iter_mut().enumerate() {
        let (pd, pe, ph, pm, pc) = if pct_mode {
            (percentile(&dps, dps[i]), percentile(&ehp, ehp[i]), percentile(&mh, mh[i]), percentile(&mv, mv[i]), percentile(&cl, cl[i]))
        } else {
            (reference(dps[i], REF_DPS), reference(ehp[i], REF_EHP), reference(mh[i], REF_MIN_HIT), reference(mv[i], REF_MOVE), reference(cl[i], REF_CLEAR))
        };
        let (value, tough) = combine(pd, pe, ph, pm);
        b.score = Score {
            value,
            dps_pct: pd,
            ehp_pct: pe,
            min_hit_pct: ph,
            tough_pct: tough,
            move_pct: pm,
            clear_pct: pc,
            both: (value.max(0.0) * pc).sqrt(),
            mode: if pct_mode { "percentil" } else { "referencia" },
        };
    }
    let key = |b: &BenchBuild| match order {
        Order::Forca => b.score.value,
        Order::Clear => b.clear.as_ref().map(|c| c.value).unwrap_or(0.0),
        Order::Ambos => b.score.both,
    };
    builds.sort_by(|a, b| key(b).total_cmp(&key(a)).then_with(|| a.label.cmp(&b.label)));
    for (i, b) in builds.iter_mut().enumerate() {
        b.rank = i + 1;
    }
    if pct_mode { "percentil" } else { "referencia" }
}

// ---------------------------------------------------------------------------------------------
// Fontes de build

/// Uma fonte resolvida: rótulo curto e texto da build (código, XML ou `new:...`).
#[derive(Debug, Clone)]
pub struct Source {
    pub label: String,
    pub text: String,
}

/// Endereço bruto do pobb.in/pastebin e chave de cache para o argumento, se for URL conhecida.
/// `Ok(None)` = não é URL. poe.ninja é recusado (API protegida): o usuário cola o código de exportação.
pub fn raw_url(arg: &str) -> Result<Option<(String, String)>> {
    let t = arg.trim();
    let rest = t.strip_prefix("https://").or_else(|| t.strip_prefix("http://")).unwrap_or(t);
    let rest = rest.strip_prefix("www.").unwrap_or(rest);
    let is_url = t.starts_with("http://") || t.starts_with("https://") || rest.starts_with("pobb.in/") || rest.starts_with("pastebin.com/") || rest.starts_with("poe.ninja");
    if !is_url || t.contains(char::is_whitespace) {
        return Ok(None);
    }
    let rest = rest.split(['?', '#']).next().unwrap_or(rest).trim_end_matches('/');
    if rest.starts_with("poe.ninja") {
        bail!("poe.ninja não é consultado (API protegida): cole o código de 'Path of Building export' da página");
    }
    if let Some(path) = rest.strip_prefix("pobb.in/") {
        let path = path.strip_suffix("/raw").unwrap_or(path);
        if path.is_empty() || path.contains("..") {
            bail!("URL do pobb.in sem id: {t}");
        }
        return Ok(Some((format!("https://pobb.in/{path}/raw"), format!("pobb-{}", path.replace('/', "_")))));
    }
    if let Some(path) = rest.strip_prefix("pastebin.com/") {
        let id = path.strip_prefix("raw/").unwrap_or(path);
        if id.is_empty() || id.contains('/') {
            bail!("URL do pastebin inválida: {t}");
        }
        return Ok(Some((format!("https://pastebin.com/raw/{id}"), format!("pastebin-{id}"))));
    }
    bail!("só pobb.in e pastebin.com são aceitos como URL (recebi {t})")
}

fn cache_dir() -> PathBuf {
    install::data_root().join("cache").join("pobb")
}

/// Baixa o código de uma URL (1 requisição). O resultado fica em cache: a página do pobb.in não muda para um id.
fn fetch(url: &str, key: &str) -> Result<String> {
    let file = cache_dir().join(format!("{key}.txt"));
    if let Ok(s) = std::fs::read_to_string(&file) {
        if !s.trim().is_empty() {
            return Ok(s);
        }
    }
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(std::time::Duration::from_secs(30))).build().into();
    let mut resp = agent
        .get(url)
        .header("User-Agent", "ExileCodex/0.1")
        .call()
        .map_err(|e| anyhow!("baixando {url}: {e}"))?;
    let body = resp.body_mut().with_config().limit(8 << 20).read_to_string().with_context(|| format!("lendo {url}"))?;
    let body = body.trim().to_string();
    if !body.starts_with('<') && codec::code_to_xml(&body).is_none() {
        bail!("{url} não devolveu um código de build do PoB");
    }
    if std::fs::create_dir_all(cache_dir()).is_ok() {
        let _ = std::fs::write(&file, &body);
    }
    // Educado com o servidor: só chega aqui quando houve requisição de verdade.
    std::thread::sleep(std::time::Duration::from_millis(250));
    Ok(body)
}

/// Resolve um argumento: `new:...`, arquivo (.xml ou com o código), URL do pobb.in/pastebin ou código colado.
pub fn resolve_source(arg: &str) -> Result<Source> {
    let t = arg.trim();
    if t.is_empty() {
        bail!("fonte vazia");
    }
    if t.starts_with("new:") {
        return Ok(Source { label: t.to_string(), text: t.to_string() });
    }
    if let Some((url, key)) = raw_url(t)? {
        let text = fetch(&url, &key)?;
        let label = key.strip_prefix("pobb-").or_else(|| key.strip_prefix("pastebin-")).unwrap_or(&key).to_string();
        return Ok(Source { label, text });
    }
    let p = std::path::Path::new(t);
    if !t.contains('\n') && !t.starts_with('<') && t.len() < 512 && p.is_file() {
        let text = std::fs::read_to_string(p).with_context(|| format!("lendo {t}"))?;
        let label = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| t.to_string());
        return Ok(Source { label, text: text.trim().to_string() });
    }
    // Código colado ou XML: valida cedo (erro claro em vez de falha do PoB).
    if !t.starts_with('<') && codec::code_to_xml(t).is_none() {
        bail!("'{}' não é código de build (base64/zlib), nem arquivo, URL ou new:", short(t));
    }
    let label = if t.starts_with('<') { "xml".to_string() } else { format!("codigo:{}", short(t)) };
    Ok(Source { label, text: t.to_string() })
}

fn short(t: &str) -> String {
    let s: String = t.chars().take(10).collect();
    if t.chars().count() > 10 { format!("{s}…") } else { s }
}

/// Linhas de um arquivo de lista: ignora vazias e comentários (`#`).
pub fn list_lines(text: &str) -> Vec<String> {
    text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(str::to_string).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(raw_url("https://pobb.in/AbC_1").unwrap().unwrap().0, "https://pobb.in/AbC_1/raw");
        assert_eq!(raw_url("pobb.in/AbC_1/raw?x=1").unwrap().unwrap().0, "https://pobb.in/AbC_1/raw");
        assert_eq!(raw_url("https://pastebin.com/raw/xYz9").unwrap().unwrap().0, "https://pastebin.com/raw/xYz9");
        assert!(raw_url("https://poe.ninja/poe2/builds/x").is_err());
        assert!(raw_url("https://exemplo.com/a").is_err());
        assert!(raw_url("eNrtVE9v2zAM").unwrap().is_none());
        assert!(raw_url("new:Witch@90").unwrap().is_none());
    }

    #[test]
    fn percentis_e_referencia() {
        let v = [1.0, 2.0, 3.0, 4.0, 5.0];
        assert!(percentile(&v, 1.0) > 0.0);
        assert!(percentile(&v, 5.0) < 100.0);
        assert!(percentile(&v, 5.0) > percentile(&v, 4.0));
        assert_eq!(percentile(&[7.0, 7.0], 7.0), 50.0);
        assert_eq!(reference(REF_DPS, REF_DPS), 50.0);
        assert!(reference(10.0 * REF_DPS, REF_DPS) < 100.0);
    }

    #[test]
    fn lista_ignora_comentarios() {
        assert_eq!(list_lines("# a\n\n new:Witch@90 \nb"), vec!["new:Witch@90".to_string(), "b".to_string()]);
    }
}

#[cfg(test)]
mod clear_tests {
    use super::*;

    fn stats(pairs: &[(&str, f64)]) -> BTreeMap<String, f64> {
        pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
    }

    #[test]
    fn clear_cresce_com_dano_area_e_velocidade() {
        let base = [("AverageDamage", 5_000.0), ("Speed", 2.0), ("Clear_monster_life", 10_000.0), ("Clear_area", 1.0), ("Clear_AreaOfEffectRadius", 20.0), ("EffectiveMovementSpeedMod", 1.2)];
        let c = Clear::from_stats(&stats(&base));
        assert!((c.kill_normal - 0.5).abs() < 1e-9 && (c.kill_magic - 0.25).abs() < 1e-9);
        assert!(c.value > 0.0 && c.radius_m == 2.0);
        let mut more = base.to_vec();
        more[0].1 = 50_000.0;
        assert!(Clear::from_stats(&stats(&more)).value > c.value, "mais dano, mais clear");
        let mut wider = base.to_vec();
        wider[4].1 = 40.0;
        assert!(Clear::from_stats(&stats(&wider)).value > c.value, "mais área, mais clear");
        let mut mover = base.to_vec();
        mover.push(("Clear_movement_skill", 1.0));
        assert!(Clear::from_stats(&stats(&mover)).value > c.value, "habilidade de movimento ajuda");
        // Teto: one-shot (abate 1) e cobertura no limite.
        let cap = Clear::from_stats(&stats(&[("AverageDamage", 1e9), ("Speed", 2.0), ("Clear_monster_life", 1.0), ("Clear_area", 1.0), ("Clear_AreaOfEffectRadius", 1000.0)]));
        assert_eq!(cap.one_shot, 1.0);
        assert_eq!(cap.coverage, CLEAR_TARGET_CAP);
    }

    #[test]
    fn ordem_aceita_nomes() {
        assert_eq!(Order::parse("forca").unwrap(), Order::Forca);
        assert_eq!(Order::parse("Clear").unwrap(), Order::Clear);
        assert_eq!(Order::parse("ambos").unwrap(), Order::Ambos);
        assert!(Order::parse("x").is_err());
    }
}
