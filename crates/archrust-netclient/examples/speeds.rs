//! Vitesses vues par le client, contre ArchCore, sans affichage : GmTest (MJ) se pose à un point, puis note pendant
//! `secondes` les créatures et joueurs en vue (TID, nom, vitesses de marche et de course des facteurs) et leurs
//! déplacements (allure, distance, temps théorique `10000 / vitesse × distance` ms, comme le client).
//!
//! ```text
//! cargo run -p archrust-netclient --example speeds -- <x> <z> [secondes] [hôte[:port]] [second]
//! ```
//! Par défaut 30 s sur 127.0.0.1:11102, compte MJ des bases de test gmtest/GmTest. Avec `second`, test2/Second entre
//! aussi, est porté au même point et court d'avant en arrière : sa vitesse vue par GmTest est celle d'un autre joueur.

use archrust_netclient::{Command, LoginClient, WorldClient, WorldEvent};
use std::collections::HashMap;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{timeout, Instant};

async fn enter(host: &str, port: u16, user: &str, name: &str) -> anyhow::Result<(mpsc::Sender<Command>, mpsc::Receiver<WorldEvent>, Vec<WorldEvent>)> {
    let mut login = LoginClient::connect(host, port).await?;
    login.authenticate(user, user).await?;
    let world = login.worlds.first().map(|w| w.name.clone()).unwrap_or_else(|| "ArchCore".into());
    login.select_world(&world).await?;
    let ticket = login.enter_world(name, &world).await?;
    login.close().await;
    let mut wc = WorldClient::connect(ticket).await?;
    let early = wc.enter().await?;
    let (etx, erx) = mpsc::channel(4096);
    let (ctx, crx) = mpsc::channel(64);
    tokio::spawn(wc.run(etx, crx));
    Ok((ctx, erx, early))
}

async fn main_inner() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let x: f64 = args.first().and_then(|a| a.parse().ok()).ok_or_else(|| anyhow::anyhow!("usage : speeds <x> <z> [secondes] [hôte:port]"))?;
    let z: f64 = args.get(1).and_then(|a| a.parse().ok()).ok_or_else(|| anyhow::anyhow!("usage : speeds <x> <z> [secondes] [hôte:port]"))?;
    let secs: u64 = args.get(2).and_then(|a| a.parse().ok()).unwrap_or(30);
    let hostport = args.get(3).cloned().unwrap_or_else(|| "127.0.0.1:11102".into());
    let (host, port) = hostport.split_once(':').map_or((hostport.as_str(), 11102), |(h, p)| (h, p.parse().unwrap_or(11102)));

    let (ctx, mut erx, early) = enter(host, port, "gmtest", "GmTest").await?;
    let mut early = early.into_iter();
    ctx.send(Command::Say(format!("/move {x:.0},{z:.0} \"GmTest\""))).await?;
    let second = if args.get(4).is_some_and(|a| a == "second") {
        let (sc, mut se, _) = enter(host, port, "test2", "Second").await?;
        tokio::time::sleep(Duration::from_millis(300)).await;
        ctx.send(Command::Say(format!("/move {x:.0},{z:.0} \"Second\""))).await?;
        // Second court 1500 unités vers l'est puis revient, toutes les 4 s ; ses événements sont écartés.
        tokio::spawn(async move { while se.recv().await.is_some() {} });
        let sc2 = sc.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let (a, b) = (glam::Vec3::new(x as f32, 0.0, z as f32), glam::Vec3::new(x as f32 + 1500.0, 0.0, z as f32));
            for i in 0.. {
                let (from, to) = if i % 2 == 0 { (a, b) } else { (b, a) };
                if sc2.send(Command::MoveTo { position: from, destination: to }).await.is_err() {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(4)).await;
            }
        });
        Some(sc)
    } else {
        None
    };

    // CID → (TID, nom, marche, course).
    let mut seen: HashMap<i32, (i32, String, Option<i32>, Option<i32>)> = HashMap::new();
    let start = Instant::now();
    let deadline = start + Duration::from_secs(secs);
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let ev = match early.next() {
            Some(ev) => ev,
            None => match timeout(left, erx.recv()).await {
                Ok(Some(ev)) => ev,
                _ => break,
            },
        };
        let t = start.elapsed().as_secs_f32();
        match ev {
            WorldEvent::CharacterSeen(c) => {
                let (w, r) = c.stats.as_ref().map_or((None, None), |s| (s.walk_speed, s.run_speed));
                if !seen.contains_key(&c.cid) {
                    println!("{t:6.1} s  vu   #{:<8} TID {:<6} {:<24} marche {:?} course {:?}", c.cid, c.tid, c.name, w, r);
                }
                seen.insert(c.cid, (c.tid, c.name, w, r));
            }
            // Un autre joueur arrive en AGPMCHARACTER op 0 (vu comme `SelfCharacter` d'un autre CID).
            WorldEvent::SelfCharacter { cid, tid, name, stats, .. } => {
                let (w, r) = stats.as_ref().map_or((None, None), |s| (s.walk_speed, s.run_speed));
                if !seen.contains_key(&cid) {
                    println!("{t:6.1} s  vu   #{cid:<8} TID {tid:<6} {name:<24} marche {w:?} course {r:?} (joueur)");
                }
                seen.insert(cid, (tid, name, w, r));
            }
            WorldEvent::CharacterMoved { cid, position, destination, fast } => {
                let Some((tid, name, w, r)) = seen.get(&cid) else { continue };
                let d = ((destination.x - position.x).powi(2) + (destination.z - position.z).powi(2)).sqrt();
                let speed = if fast { r } else { w };
                let ms = speed.filter(|v| *v > 0).map(|v| 10_000.0 / v as f32 * d);
                println!(
                    "{t:6.1} s  bouge #{cid:<8} TID {tid:<6} {name:<24} {} {d:7.0} u  vitesse {:?}  ≈ {} ms",
                    if fast { "course" } else { "marche" },
                    speed,
                    ms.map_or("?".into(), |m| format!("{m:.0}"))
                );
            }
            WorldEvent::Disconnected(why) => anyhow::bail!("déconnecté : {why}"),
            _ => {}
        }
    }
    ctx.send(Command::Quit).await.ok();
    if let Some(sc) = second {
        sc.send(Command::Quit).await.ok();
    }
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    main_inner().await
}
