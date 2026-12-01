//! Tests de RÉGRESSION nommés pour les bugs passés (règle d'or : un fix = un test
//! `regression_*`). Chaque test encode un incident réel tiré de l'historique git.
//!
//! - `regression_freeze_spawn_rafale` : commit 3005d38 — au spawn, une rafale de
//!   centaines de paquets remplissait le channel mpsc et play_turn ne rendait
//!   jamais la main (freeze). Contrat : max 32 paquets "silencieux"/appel puis
//!   Event::Idle (les paquets qui produisent un Event retournent immédiatement).
//! - `regression_paquet_inconnu_ignore` : un paquet avec un id inconnu ne doit
//!   jamais casser la lecture (le paquet suivant doit être livré normalement).
//! - `regression_keepalive_rafale_deux_pongs` : deux keep-alives reçus d'un coup
//!   doivent chacun recevoir leur pong (pas de réponse perdue/décalée).

mod common;

use common::*;
use librebot_rs::bot::{Bot, Event};
use librebot_rs::protocol::Body;
use std::time::Duration;
use tokio::time::timeout;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn regression_freeze_spawn_rafale_100_paquets() {
    // Rafale de 100 keep-alives (0x26) : paquets "silencieux" traités en interne
    // par play_turn — c'est exactement le scénario du freeze au spawn (3005d38) :
    // sans plafond à 32 paquets/appel, la boucle interne ne yield jamais.
    let (listener, addr) = free_listener().await;
    let server = tokio::spawn(async move {
        let mut conn = prologue(listener).await;
        conn.send(0x2b, &login_body(9)).await.unwrap();
        for i in 0..100i64 {
            conn.send(0x26, &i.to_be_bytes()).await.unwrap();
        }
        // paquet "fin" qui produit un Event pour débloquer la dernière lecture
        let mut chat = nbt_text_compound("fin");
        chat.push(0);
        conn.send(0x6c, &chat).await.unwrap();
        // le bot doit avoir répondu 100 pongs (0x18), dans l'ordre, sans perte
        for i in 0..100i64 {
            let pong = expect(&mut conn, 0x18).await;
            assert_eq!(Body(&pong).i64(), i, "pong perdu/décalé à l'index {i}");
        }
    });

    let mut bot = Bot::connect(&addr.ip().to_string(), addr.port(), "LibreBot")
        .await
        .unwrap();
    assert!(
        matches!(bot.play_turn().await.unwrap(), Event::Connected),
        "attendu Connected"
    );

    let mut idles = 0usize;
    let mut fin = false;
    while !fin {
        match timeout(Duration::from_secs(5), bot.play_turn()).await {
            Ok(Ok(Event::Idle)) => idles += 1,
            Ok(Ok(Event::Chat(t))) => {
                assert_eq!(t, "fin");
                fin = true;
            }
            Ok(Ok(_)) => {}
            Ok(Err(e)) => panic!("erreur de lecture (régression freeze ?) : {e}"),
            Err(_) => panic!(
                "TIMEOUT — play_turn bloqué, freeze au spawn (régression 3005d38) après {idles} Idle"
            ),
        }
    }
    assert!(
        idles >= 3,
        "play_turn doit rendre la main (Event::Idle) tous les 32 paquets max : 100 paquets → ≥3 Idle, reçu {idles}"
    );
    server.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn regression_paquet_inconnu_ignore() {
    let (listener, addr) = free_listener().await;
    let server = tokio::spawn(async move {
        let mut conn = prologue(listener).await;
        conn.send(0x2b, &login_body(10)).await.unwrap();
        // id 0x7f inconnu du bot + payload quelconque
        conn.send(0x7f, &[0xde, 0xad, 0xbe, 0xef]).await.unwrap();
        let mut chat = nbt_text_compound("après le paquet inconnu");
        chat.push(0);
        conn.send(0x6c, &chat).await.unwrap();
        tokio::time::sleep(Duration::from_secs(5)).await;
    });

    let mut bot = Bot::connect(&addr.ip().to_string(), addr.port(), "LibreBot")
        .await
        .unwrap();
    assert!(matches!(bot.play_turn().await.unwrap(), Event::Connected));

    match timeout(Duration::from_secs(5), bot.play_turn()).await {
        Ok(Ok(Event::Chat(t))) => assert_eq!(t, "après le paquet inconnu"),
        Ok(Ok(other)) => panic!("attendu Chat après paquet inconnu, reçu {other:?}"),
        Ok(Err(e)) => panic!("le paquet inconnu a provoqué une erreur : {e}"),
        Err(_) => panic!("timeout après paquet inconnu — lecture cassée"),
    }
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn regression_keepalive_rafale_deux_pongs() {
    let (listener, addr) = free_listener().await;
    let server = tokio::spawn(async move {
        let mut conn = prologue(listener).await;
        conn.send(0x2b, &login_body(11)).await.unwrap();
        // deux keep-alives (0x26) envoyés d'un coup
        conn.send(0x26, &111i64.to_be_bytes()).await.unwrap();
        conn.send(0x26, &222i64.to_be_bytes()).await.unwrap();
        // le bot doit répondre 0x18 (pong) avec le même id, dans l'ordre
        let r1 = expect(&mut conn, 0x18).await;
        let r2 = expect(&mut conn, 0x18).await;
        assert_eq!(Body(&r1).i64(), 111, "premier pong perdu ou décalé");
        assert_eq!(Body(&r2).i64(), 222, "second pong perdu ou décalé");
    });

    let mut bot = Bot::connect(&addr.ip().to_string(), addr.port(), "LibreBot")
        .await
        .unwrap();
    assert!(matches!(bot.play_turn().await.unwrap(), Event::Connected));
    // un seul play_turn peut traiter les deux keep-alives (en interne, puis Idle)
    let _ = timeout(Duration::from_secs(5), bot.play_turn())
        .await
        .unwrap();

    server.await.unwrap();
}
