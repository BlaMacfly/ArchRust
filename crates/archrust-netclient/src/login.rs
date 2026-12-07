//! Serveur de connexion (port 11002) : mondes, compte, personnages, entrée dans le monde.
//!
//! Séquence relevée dans le client et validée avec ArchCore :
//!
//! ```text
//! WORLD  op 0  → WORLD op 2 : bloc "Nom=Groupe=0=Statut=Drapeau;…"
//! LOGIN  op 0  → LOGIN op 0 : clé de hachage (8 caractères, champ 1)
//! LOGIN  op 1  (compte et mot de passe chiffrés RC4 avec la clé) → LOGIN op 1, ou op 15 + résultat
//! LOGIN  op 3  (nom du monde, champ 7) → op 3, puis op 4 par personnage (mini CHAR_INFO), op 5
//! LOGIN  op 6  → un paquet CHARACTER par personnage (suivi de GUILD op 8 s'il est d'une guilde), puis LOGIN op 7
//! LOGIN  op 10 → personnages de base de l'écran de création, puis LOGIN op 10
//! LOGIN  op 11 (mini CHAR_INFO : TID, nom, cheveux, visage) → op 11, CHARACTER, op 12 (CID champ 6)
//! LOGIN  op 8  (mini CHAR_INFO : nom) → CHAR_MANAGER op 11 (clé d'auth champ 6), LOGIN op 8 (adresse champ 9)
//! LOGIN  op 17 (S → C, avant l'op 7) : compensation du compte (mini COMPEN_INFO au champ 8, `FUN_14072ba00`)
//! LOGIN  op 18 / 19 (compte champ 2, monde champ 7, mini CHAR_INFO : nom) : personnage retenu, choix annulé
//!        (`FUN_14072cb50`)
//! ```

use crate::connection::{Connection, Incoming, NetError};
use archrust_crypto::capi_crypt;
use archrust_protocol::packet::{build_mini, decode_mini, sparse, Value};
use archrust_protocol::schema::{char_mgr_op, login_op, main, mini, packet_type, world_op};

/// Monde annoncé par le serveur de connexion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorldInfo {
    pub name: String,
    pub group: String,
    pub status: i32,
    pub flag: i32,
}

/// Personnage tel que listé à l'écran de sélection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CharacterSummary {
    pub cid: i32,
    pub tid: i32,
    pub name: String,
    pub level: i32,
    /// Visage et coiffure (champs 20 et 21 du paquet CHARACTER), 0 s'ils manquent.
    pub face: i32,
    pub hair: i32,
    /// Expérience (`FACTOR_POINT` 3 + 4 << 32) et points de meurtrier (`FACTOR_STATUS` 11) des facteurs.
    pub exp: u64,
    pub murderer: i32,
    /// Guilde, donnée par l'op 8 de guilde qui suit le paquet CHARACTER (`FUN_1401fa8b0` d'Archonia retrouve le
    /// personnage par le nom du membre, champ 16).
    pub guild: Option<String>,
}

/// Compensation offerte au compte (`FUN_1405a32a0` d'Archonia) : objets que le joueur attribue à l'un de ses
/// personnages à l'écran de sélection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compensation {
    pub id: i32,
    /// 3 ou 4 : réservée au personnage `character` (`FUN_1405aa820`).
    pub kind: i32,
    pub character: String,
    /// Objets (TID, quantité), 10 au plus (`FUN_1402b2f30` : « TID:quantité » séparés par des virgules).
    pub items: Vec<(i32, i64)>,
    pub description: String,
}

impl Compensation {
    pub fn allows(&self, name: &str) -> bool {
        !matches!(self.kind, 3 | 4) || self.character == name
    }
}

/// « TID:quantité,… » lu comme Archonia (10 entrées au plus, entrées illisibles écartées).
pub fn compensation_items(text: &str) -> Vec<(i32, i64)> {
    text.split(',')
        .filter_map(|e| {
            let (t, n) = e.trim().split_once(':')?;
            Some((t.trim().parse().ok()?, n.trim().parse().ok()?))
        })
        .take(10)
        .collect()
}

/// Op 17 : compensation lue dans le mini du champ 8 ; `None` sans identifiant.
pub fn compensation(p: &Incoming) -> Option<Compensation> {
    let (_, v) = decode_mini(mini::LOGIN_COMPEN_INFO, p.get(8).and_then(Value::as_bytes)?).ok()?;
    let int = |i: usize| v.get(i).cloned().flatten().and_then(|x| x.as_i64()).unwrap_or(0) as i32;
    let txt = |i: usize| v.get(i).cloned().flatten().and_then(|x| x.as_text()).unwrap_or_default();
    let description = v.get(4).cloned().flatten().and_then(|x| x.as_bytes().map(|b| encoding_rs::WINDOWS_1252.decode(b).0.trim_end_matches('\0').to_string())).unwrap_or_default();
    let id = int(0);
    (id != 0).then(|| Compensation { id, kind: int(1), character: txt(2), items: compensation_items(&txt(3)), description })
}

/// Billet d'entrée remis par le serveur de connexion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorldTicket {
    pub character: String,
    pub world: String,
    pub auth_key: i32,
    pub host: String,
    pub port: u16,
    /// Langue souhaitée, reprise au `HELLO` de la connexion au monde.
    pub language: Option<String>,
}

pub struct LoginClient {
    pub conn: Connection,
    pub worlds: Vec<WorldInfo>,
    pub hash_key: String,
    pub names: Vec<String>,
    /// Compensation annoncée avec la dernière liste des personnages (op 17).
    pub compensation: Option<Compensation>,
}

fn text(v: Option<&Value>) -> String {
    v.and_then(Value::as_text).unwrap_or_default()
}

/// Analyse la liste des mondes `Nom=Groupe=0=Statut=Drapeau;…`.
pub fn parse_world_list(s: &str) -> Vec<WorldInfo> {
    s.split(';')
        .filter(|e| !e.trim().is_empty())
        .filter_map(|e| {
            let f: Vec<&str> = e.split('=').collect();
            Some(WorldInfo {
                name: f.first()?.to_string(),
                group: f.get(1).unwrap_or(&"").to_string(),
                status: f.get(3).and_then(|s| s.parse().ok()).unwrap_or(0),
                flag: f.get(4).and_then(|s| s.parse().ok()).unwrap_or(0),
            })
        })
        .collect()
}

/// Niveau d'un paquet CHARACTER : mini facteurs (champ 7) → mini statut (index 1) → champ 7.
pub fn character_summary(p: &Incoming) -> Option<CharacterSummary> {
    let cid = p.get(1)?.as_i64()? as i32;
    let tid = p.get(2)?.as_i64()? as i32;
    let name = p.get(3).and_then(Value::as_text).unwrap_or_default();
    let level = p
        .get(7)
        .and_then(Value::as_bytes)
        .and_then(|f| decode_mini(mini::CHAR_FACTORS, f).ok())
        .and_then(|(_, v)| v.get(1).cloned().flatten())
        .and_then(|st| st.as_bytes().map(|b| b.to_vec()))
        .and_then(|st| decode_mini(mini::FACTOR_STATUS, &st).ok())
        .and_then(|(_, v)| v.get(7).cloned().flatten())
        .and_then(|v| v.as_i64())
        .unwrap_or(0) as i32;
    let stats = p.get(7).and_then(Value::as_bytes).and_then(crate::world::decode_character_stats);
    Some(CharacterSummary {
        cid,
        tid,
        name,
        level,
        face: p.get(20).and_then(Value::as_i64).unwrap_or(0) as i32,
        hair: p.get(21).and_then(Value::as_i64).unwrap_or(0) as i32,
        exp: stats.as_ref().and_then(|s| s.exp).unwrap_or(0),
        murderer: stats.as_ref().and_then(|s| s.murderer).unwrap_or(0),
        guild: None,
    })
}

/// Op 8 de guilde (`CHAR_DATA`) : nom du membre (mini GUILD_MEMBER du champ 16) et nom de la guilde (champ 2).
pub fn guild_char_data(p: &Incoming) -> Option<(String, String)> {
    if !p.is(packet_type::GUILD, Some(crate::guild::op::CHAR_DATA as i64)) {
        return None;
    }
    let guild = p.get(2).and_then(Value::as_text).filter(|g| !g.is_empty())?;
    let (_, m) = decode_mini(mini::GUILD_MEMBER, p.get(16).and_then(Value::as_bytes)?).ok()?;
    let member = m.first().cloned().flatten().and_then(|v| v.as_text())?;
    Some((member, guild))
}

impl LoginClient {
    /// Se connecte, fait la poignée de main, récupère la liste des mondes et la clé de hachage.
    pub async fn connect(host: &str, port: u16) -> Result<Self, NetError> {
        Self::connect_with(host, port, None).await
    }

    /// Comme `connect`, en annonçant la langue souhaitée au `HELLO` (capacité `language/1` des
    /// extensions ArchRust) ; elle suit ensuite le billet d'entrée dans le monde.
    pub async fn connect_with(host: &str, port: u16, language: Option<&str>) -> Result<Self, NetError> {
        let mut conn = Connection::connect("login", host, port).await?;
        conn.language = language.map(str::to_string);
        conn.handshake().await?;

        conn.send(
            main::WORLD,
            &sparse(main::WORLD, &[(0, Value::I8(world_op::SERVER_LIST_REQ))]),
        )
        .await?;
        let ans = conn
            .expect(packet_type::WORLD, Some(world_op::SERVER_LIST_ANS as i64))
            .await?;
        let worlds = parse_world_list(&text(ans.get(3)));
        log::info!(
            "[login] mondes : {:?}",
            worlds.iter().map(|w| &w.name).collect::<Vec<_>>()
        );

        conn.send(
            main::LOGIN,
            &sparse(main::LOGIN, &[(0, Value::I8(login_op::HASHKEY))]),
        )
        .await?;
        let hk = conn
            .expect(packet_type::LOGIN, Some(login_op::HASHKEY as i64))
            .await?;
        let hash_key = text(hk.get(1));
        if hash_key.is_empty() {
            return Err(NetError::Server("clé de hachage vide".into()));
        }
        Ok(Self {
            conn,
            worlds,
            hash_key,
            names: Vec::new(),
            compensation: None,
        })
    }

    /// Authentifie le compte. Rend l'erreur du serveur (code de résultat) en cas de refus.
    pub async fn authenticate(&mut self, user: &str, password: &str) -> Result<(), NetError> {
        let enc_user = capi_crypt(&self.hash_key, user.as_bytes());
        let enc_pass = capi_crypt(&self.hash_key, password.as_bytes());
        let values = sparse(
            main::LOGIN,
            &[
                (0, Value::I8(login_op::USER_LOGIN)),
                (2, Value::Str(enc_user.clone())),
                (3, Value::I8(enc_user.len() as i8)),
                (4, Value::Str(enc_pass.clone())),
                (5, Value::I8(enc_pass.len() as i8)),
            ],
        );
        self.conn.send(main::LOGIN, &values).await?;
        let ans = self.conn.expect(packet_type::LOGIN, None).await?;
        if ans.op() == Some(login_op::LOGIN_RESULT as i64) {
            let code = ans.get(10).and_then(Value::as_i64).unwrap_or(-1);
            return Err(NetError::Server(format!(
                "connexion refusée (résultat {code})"
            )));
        }
        log::info!("[login] compte authentifié (op {:?})", ans.op());
        Ok(())
    }

    /// Choisit un monde et récupère les noms de personnages (op 3/4/5).
    pub async fn select_world(&mut self, world: &str) -> Result<Vec<String>, NetError> {
        self.conn
            .send(
                main::LOGIN,
                &sparse(
                    main::LOGIN,
                    &[(0, Value::I8(login_op::UNION_INFO)), (7, Value::str(world))],
                ),
            )
            .await?;
        self.conn
            .expect(packet_type::LOGIN, Some(login_op::UNION_INFO as i64))
            .await?;
        let mut names = Vec::new();
        loop {
            let p = self.conn.expect(packet_type::LOGIN, None).await?;
            match p.op().map(|o| o as i8) {
                Some(login_op::CHAR_NAME_FINISH) => break,
                Some(login_op::CHAR_NAME) => {
                    if let Some(info) = p.get(8).and_then(Value::as_bytes) {
                        let (_, v) = decode_mini(mini::LOGIN_CHAR_INFO, info)?;
                        names.push(text(v.get(1).and_then(|x| x.as_ref())));
                    }
                }
                _ => {}
            }
        }
        self.names = names.clone();
        Ok(names)
    }

    /// Liste détaillée des personnages (op 6 → paquets CHARACTER → op 7).
    pub async fn list_characters(&mut self) -> Result<Vec<CharacterSummary>, NetError> {
        self.conn
            .send(
                main::LOGIN,
                &sparse(main::LOGIN, &[(0, Value::I8(login_op::CHAR_LIST))]),
            )
            .await?;
        let mut chars = Vec::new();
        self.compensation = None;
        loop {
            let p = self
                .conn
                .expect_where("liste des personnages", |p| {
                    p.packet_type == packet_type::CHARACTER
                        || p.is(packet_type::GUILD, Some(crate::guild::op::CHAR_DATA as i64))
                        || p.is(packet_type::LOGIN, Some(login_op::CHAR_LIST_FINISH as i64))
                        || p.is(packet_type::LOGIN, Some(login_op::COMPEN_INFO as i64))
                })
                .await?;
            if p.is(packet_type::LOGIN, Some(login_op::COMPEN_INFO as i64)) {
                self.compensation = compensation(&p);
                continue;
            }
            if p.packet_type == packet_type::LOGIN {
                break;
            }
            if let Some((member, guild)) = guild_char_data(&p) {
                if let Some(c) = chars.iter_mut().find(|c: &&mut CharacterSummary| c.name == member) {
                    c.guild = Some(guild);
                }
                continue;
            }
            if let Some(c) = character_summary(&p) {
                chars.push(c);
            }
        }
        Ok(chars)
    }

    /// Entre dans l'écran de création (op 10) et rend les modèles de base que le serveur propose
    /// (un paquet CHARACTER par modèle : TID, nom de classe ; CID réservés à l'écran).
    pub async fn enter_creation(&mut self) -> Result<Vec<CharacterSummary>, NetError> {
        self.conn
            .send(
                main::LOGIN,
                &sparse(
                    main::LOGIN,
                    &[(0, Value::I8(login_op::CHAR_CREATION_ENTER))],
                ),
            )
            .await?;
        let mut bases = Vec::new();
        loop {
            let p = self
                .conn
                .expect_where("écran de création", |p| {
                    p.packet_type == packet_type::CHARACTER
                        || p.is(
                            packet_type::LOGIN,
                            Some(login_op::CHAR_CREATION_ENTER as i64),
                        )
                })
                .await?;
            if p.packet_type == packet_type::LOGIN {
                break;
            }
            if let Some(c) = character_summary(&p) {
                bases.push(c);
            }
        }
        Ok(bases)
    }

    /// Personnage retenu pour la compensation (op 18) ou choix annulé (op 19), sans réponse du serveur.
    pub async fn choose_compensation(&mut self, account: &str, world: &str, name: &str, select: bool) -> Result<(), NetError> {
        let info = build_mini(mini::LOGIN_CHAR_INFO, &sparse(mini::LOGIN_CHAR_INFO, &[(1, Value::str(name))]))?;
        let op = if select { login_op::COMPEN_SELECT } else { login_op::COMPEN_CANCEL };
        self.conn
            .send(main::LOGIN, &sparse(main::LOGIN, &[(0, Value::I8(op)), (2, Value::str(account)), (7, Value::str(world)), (8, Value::Packet(info))]))
            .await?;
        Ok(())
    }

    /// Supprime un personnage du compte (op 13, nom dans le mini-paquet) ; attend la réponse op 13.
    pub async fn delete_character(&mut self, name: &str) -> Result<(), NetError> {
        let info = build_mini(
            mini::LOGIN_CHAR_INFO,
            &sparse(mini::LOGIN_CHAR_INFO, &[(1, Value::str(name))]),
        )?;
        self.conn
            .send(
                main::LOGIN,
                &sparse(
                    main::LOGIN,
                    &[
                        (0, Value::I8(login_op::DELETE_CHAR)),
                        (8, Value::Packet(info)),
                    ],
                ),
            )
            .await?;
        self.conn
            .expect(packet_type::LOGIN, Some(login_op::DELETE_CHAR as i64))
            .await?;
        self.names.retain(|n| !n.eq_ignore_ascii_case(name));
        Ok(())
    }

    /// Crée un personnage (op 11) ; rend sa fiche (CID, TID, nom, niveau, visage, coiffure).
    pub async fn create_character(
        &mut self,
        name: &str,
        tid: i32,
        hair: i32,
        face: i32,
    ) -> Result<CharacterSummary, NetError> {
        let info = build_mini(
            mini::LOGIN_CHAR_INFO,
            &sparse(
                mini::LOGIN_CHAR_INFO,
                &[
                    (0, Value::I32(tid)),
                    (1, Value::str(name)),
                    (6, Value::I32(hair)),
                    (7, Value::I32(face)),
                ],
            ),
        )?;
        self.conn
            .send(
                main::LOGIN,
                &sparse(
                    main::LOGIN,
                    &[
                        (0, Value::I8(login_op::CREATE_CHAR)),
                        (8, Value::Packet(info)),
                    ],
                ),
            )
            .await?;
        let ans = self.conn.expect(packet_type::LOGIN, None).await?;
        if ans.op() == Some(login_op::LOGIN_RESULT as i64) {
            let code = ans.get(10).and_then(Value::as_i64).unwrap_or(-1);
            return Err(NetError::LoginResult(code));
        }
        let created = self.conn.expect(packet_type::CHARACTER, None).await?;
        let mut summary = character_summary(&created).unwrap_or(CharacterSummary {
            cid: 0,
            tid,
            name: name.to_string(),
            level: 1,
            face,
            hair,
            exp: 0,
            murderer: 0,
            guild: None,
        });
        let fin = self
            .conn
            .expect(
                packet_type::LOGIN,
                Some(login_op::CREATE_CHAR_FINISH as i64),
            )
            .await?;
        if let Some(cid) = fin.get(6).and_then(Value::as_i64) {
            summary.cid = cid as i32;
        }
        self.names.push(name.to_string());
        Ok(summary)
    }

    /// Demande l'entrée dans le monde avec un personnage ; rend le billet (clé d'auth + adresse).
    pub async fn enter_world(
        &mut self,
        character: &str,
        world: &str,
    ) -> Result<WorldTicket, NetError> {
        let info = build_mini(
            mini::LOGIN_CHAR_INFO,
            &sparse(mini::LOGIN_CHAR_INFO, &[(1, Value::str(character))]),
        )?;
        self.conn
            .send(
                main::LOGIN,
                &sparse(
                    main::LOGIN,
                    &[
                        (0, Value::I8(login_op::WORLD_ENTER)),
                        (8, Value::Packet(info)),
                    ],
                ),
            )
            .await?;
        let auth = self
            .conn
            .expect(
                packet_type::CHAR_MANAGER,
                Some(char_mgr_op::AUTH_KEY as i64),
            )
            .await?;
        let auth_key = auth.get(6).and_then(Value::as_i64).unwrap_or(0) as i32;
        let enter = self
            .conn
            .expect(packet_type::LOGIN, Some(login_op::WORLD_ENTER as i64))
            .await?;
        let addr_mini = enter
            .get(9)
            .and_then(Value::as_bytes)
            .ok_or_else(|| NetError::Server("adresse du monde absente".into()))?;
        let (_, v) = decode_mini(mini::LOGIN_SERVER_INFO, addr_mini)?;
        let address = text(v.first().and_then(|x| x.as_ref()));
        let (host, port) = address
            .rsplit_once(':')
            .and_then(|(h, p)| p.parse::<u16>().ok().map(|p| (h.to_string(), p)))
            .ok_or_else(|| NetError::Server(format!("adresse du monde invalide {address:?}")))?;
        log::info!("[login] billet pour {character}@{world} : clé {auth_key}, monde {host}:{port}");
        Ok(WorldTicket {
            character: character.to_string(),
            world: world.to_string(),
            auth_key,
            host,
            port,
            language: self.conn.language.clone(),
        })
    }

    /// Retour à la sélection des personnages depuis le monde (voir `return_login`) : nouvelle connexion au
    /// serveur de connexion, op 6 (compte, clé du monde) au lieu de la demande de clé de hachage, clé de hachage
    /// reçue, connexion avec le compte et le mot de passe gardés, op 7 attendu ; puis, comme FUN_14072d9e0
    /// d'Archonia, le monde choisi (op 3/4/5) et la liste des personnages (op 6/7). La liste des mondes n'est pas
    /// redemandée (le client garde la sienne).
    pub async fn return_to_selection(
        host: &str,
        port: u16,
        language: Option<&str>,
        account: &str,
        password: &str,
        key: i32,
        world: &str,
    ) -> Result<(Self, Vec<CharacterSummary>), NetError> {
        let mut conn = Connection::connect("login", host, port).await?;
        conn.language = language.map(str::to_string);
        conn.handshake().await?;
        let (schema, values) = crate::return_login::reconnect_packet(account, key);
        conn.send(schema, &values).await?;
        let hk = conn
            .expect_where("clé de hachage du retour", |p| {
                p.is(packet_type::LOGIN, Some(login_op::HASHKEY as i64)) || p.is(packet_type::LOGIN, Some(login_op::LOGIN_RESULT as i64))
            })
            .await?;
        if hk.op() == Some(login_op::LOGIN_RESULT as i64) {
            let code = hk.get(10).and_then(Value::as_i64).unwrap_or(-1);
            return Err(NetError::Server(format!("retour à la sélection refusé (résultat {code})")));
        }
        let hash_key = text(hk.get(1));
        if hash_key.is_empty() {
            return Err(NetError::Server("clé de hachage vide".into()));
        }
        let mut login = Self { conn, worlds: Vec::new(), hash_key, names: Vec::new(), compensation: None };
        login.authenticate(account, password).await?;
        login
            .conn
            .expect(packet_type::RETURN_TO_LOGIN, Some(crate::return_login::op::END_PROCESS as i64))
            .await?;
        log::info!("[login] retour à la sélection des personnages : fin (0x2F op 7)");
        login.select_world(world).await?;
        let chars = login.list_characters().await?;
        Ok((login, chars))
    }

    pub async fn close(self) {
        self.conn.close().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn world_list() {
        let w = parse_world_list("ArchCore=ArchCore=0=4=4;Autre=G=0=1=2;");
        assert_eq!(w.len(), 2);
        assert_eq!(w[0].name, "ArchCore");
        assert_eq!(w[1].status, 1);
    }

    #[test]
    fn guilde_de_la_selection() {
        use archrust_protocol::packet::{build_packet, decode_packet};
        let s = mini::GUILD_MEMBER;
        let member = Value::Packet(build_mini(s, &sparse(s, &[(0, Value::str("Alice")), (1, Value::I32(10))])).unwrap());
        let values = sparse(main::GUILD, &[(0, Value::I8(crate::guild::op::CHAR_DATA)), (1, Value::I32(7)), (2, Value::str("Lames")), (16, member)]);
        let raw = build_packet(main::GUILD, &values).unwrap();
        let p = Incoming { packet_type: main::GUILD.id, packet: Some(decode_packet(main::GUILD, &raw).unwrap()), raw };
        assert_eq!(guild_char_data(&p), Some(("Alice".to_string(), "Lames".to_string())));
    }

    /// Op 17 (`FUN_14072ba00`) : mini COMPEN_INFO au champ 8 ; liste « TID:quantité » (`FUN_1402b2f30`).
    #[test]
    fn compensation_de_la_selection() {
        use archrust_protocol::packet::{build_packet, decode_packet};
        assert_eq!(compensation_items("190:5, 191:1,x,193:2"), vec![(190, 5), (191, 1), (193, 2)]);
        let s = mini::LOGIN_COMPEN_INFO;
        let info = Value::Packet(build_mini(s, &sparse(s, &[(0, Value::I32(7)), (1, Value::I32(3)), (2, Value::str("Alice")), (3, Value::str("190:2")), (4, Value::Block(b"Merci".to_vec()))])).unwrap());
        let values = sparse(main::LOGIN, &[(0, Value::I8(login_op::COMPEN_INFO)), (2, Value::str("compte")), (8, info)]);
        let raw = build_packet(main::LOGIN, &values).unwrap();
        let p = Incoming { packet_type: main::LOGIN.id, packet: Some(decode_packet(main::LOGIN, &raw).unwrap()), raw };
        let c = compensation(&p).expect("compensation");
        assert_eq!((c.id, c.kind, c.character.as_str(), c.items.clone(), c.description.as_str()), (7, 3, "Alice", vec![(190, 2)], "Merci"));
        assert!(c.allows("Alice") && !c.allows("Bob"));
    }
}
