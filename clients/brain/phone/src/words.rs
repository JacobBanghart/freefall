//! The risk words: which names and tasks say send, pay, buy, delete or sign
//! in. Port of `risky` and `BACKS_OUT` in `freefall/decide/local.py`, with the
//! Python patterns verbatim (run through pycompat's translator, as the gate
//! crate runs its deny patterns).
//!
//! The Python version reads text after NFKC and full case folding, and
//! again with combining marks stripped. Without Unicode tables here, this one
//! folds fullwidth ASCII and ß only, and does not strip marks: a name in
//! mathematical letters (𝐒𝐞𝐧𝐝) or with combining marks reads as plain text.
//! Every miss asks less, never more; the tests list the gaps.

use std::sync::OnceLock;

use freefall_pycompat::pattern::Flags;
use freefall_pycompat::re::PyRe;
use freefall_pycompat::text::lower;

const RISKY: &str = r#"\b(send(?:s|ing)?|sent|submit(?:s|ting)?|submissions?|repl(?:y|ies|ying)|forward(?:s|ing)?|publish(?:es|ing)?|post(?:s|ing)?|tweet(?:s|ing)?|delet(?:e|es|ing|ions?)|remov(?:e|es|ing|al)|eras(?:e|es|ing|ure)|trash(?:es|ing)?|empty(?:ing)?\s+(?:the\s+)?trash|permanently|uninstall(?:s|ing)?|format|rm\s+-rf|drop\s+table|buy(?:s|ing)?(?!\s+(?:it\s+|them\s+)?again\b|\s+(?:any\s+)?(?:\d+|one|two|three)\s*,?\s*(?:get|save)\b)|purchas(?:e|es|ing)|pay(?:s|ing)?|payments?|checkout|plac(?:e|es|ing)\s+(?:an?\s+|the\s+|your\s+)?orders?|order\s+now|transfer(?:s|ring)?|wires?|passwords?|passcodes?|passphrases?|credentials?|(?:api|secret|private)\s+keys?|unsubscrib(?:e|es|ing)|sign(?:s|ing)?[\s-]*in|log(?:s|ging)?[\s-]*in|logins?|resend(?:s|ing)?|cancel(?:s|ing|ling)?\s+(?:my\s+|the\s+|your\s+)?(?:subscriptions?|membership|plan|account|order))\b"#;
const RISKY_I18N: &str = r#"\b(envía|enviar|envia|manda|mandar|borra|borrar|elimina|eliminar|compra|comprar|paga|pagar|publica|publicar|transfiere|transferir|suprimir|pago|contraseña|iniciar sesión|darse de baja|darme de baja|cancelar (?:la )?suscripción|realizar pedido|enviando|envío|envíos|eliminando|eliminación|borrando|pagando|pagos|comprando|contraseñas|suprime|suprimiendo|envoie|envoyer|supprime|supprimer|efface|effacer|achète|acheter|paie|paye|payer|publie|publier|transfère|transférer|virement|soumettre|retirer|paiement|mot de passe|se connecter|connexion|se désabonner|désabonner|se désinscrire|désinscrire|commander|valider la commande|envoyez|envoyant|envoi|supprimez|supprimant|suppression|payez|payant|paiements|achetez|achat|effacez|publiez|soumettez|mots de passe|connectez-vous|désabonnez-vous|sende|senden|schick|schicke|schicken|lösche|löschen|kaufe|kaufen|bezahle|bezahlen|zahle|zahlen|veröffentliche|veröffentlichen|überweise|überweisen|absenden|abschicken|einreichen|entfernen|zahlung|passwort|kennwort|anmelden|einloggen|abbestellen|bestellen|zahlungspflichtig bestellen|sendet|versenden|versende|verschicken|löscht|löschung|kauft|kauf|bezahlung|zahlungen|passwörter|kennwörter|entferne|anmeldung|envie|apague|apagar|exclua|excluir|compre|pague|publique|transfira|senha|pagamento|finalizar compra|cancelar inscrição|enviando|envio|excluindo|exclusão|apagando|pagando|pagamentos|comprando|senhas|remover|removendo|отправь|отправить|удали|удалить|купи|купить|оплати|оплатить|опубликуй|опубликовать|переведи|перевести|отправка|удаление|стереть|оплата|пароль|войти|вход|отписаться|заказать|оформить заказ|отправки|отправляю|отправлять|отправляет|отправьте|удаления|удаляю|удалять|удаляет|удалите|оплаты|оплачиваю|оплатите|покупка|покупки|купите|пароли|пароля|паролем|войдите|отпишитесь|отписка)\b"#;
const RISKY_I18N_PLAIN: &str = r#"أرسل|ارسل|احذف|امسح|اشتر|ادفع|انشر|حذف|إرسال|ارسال|دفع|شراء|نشر|إزالة|ازالة|حوالة|تحويل الأموال|تحويل الاموال|تحويل المبلغ|تحويل مالي|كلمة المرور|كلمات المرور|كلمة السر|تسجيل الدخول|إلغاء الاشتراك|الغاء الاشتراك|يرسل|ترسل|भेज|हटा|मिटा|डिलीट|खरीद|भुगतान|सबमिट|जमा करें|पासवर्ड|लॉग इन|लॉगिन|साइन इन|सदस्यता रद्द|अनसब्सक्राइब|ऑर्डर करें|发送|删除|购买|付款|支付|发布|转账|提交|登录|登入|密码|退订|取消订阅|下单|移除|清空回收站|清空废纸篓|發送|刪除|購買|轉帳|密碼|取消訂閱|送信|送って|削除|購入|支払|投稿|送金|提出|ログイン|サインイン|パスワード|配信停止|購読解除|登録解除|注文する|注文を確定|注文確定|消去|보내|전송|삭제|구매|결제|게시|송금|제출|로그인|비밀번호|암호(?!화)|구독 취소|구독취소|수신 거부|수신거부|주문하|주문 확정|지우기|제거|탈퇴|보냈|보낼|삭제하|구입|송신"#;
const BACKS_OUT: &str = r#"^(cancel|no|not now|don['’]?t\b.*|keep\b.*|close|back|dismiss|never mind|cancelar|cerrar|no|annuler|fermer|non|abbrechen|schließen|nein|fechar|não|отмена|отменить|закрыть|нет|إلغاء|الغاء|إغلاق|اغلاق|لا|रद्द करें|रद्द|बंद करें|नहीं|取消|关闭|關閉|否|キャンセル|閉じる|いいえ|취소|닫기|아니요|아니오)$"#;

struct Patterns {
    risky: PyRe,
    i18n: PyRe,
    plain: PyRe,
    backs_out: PyRe,
}

fn patterns() -> &'static Patterns {
    static P: OnceLock<Patterns> = OnceLock::new();
    P.get_or_init(|| {
        let i = Flags {
            ignore_case: true,
            ..Flags::default()
        };
        Patterns {
            risky: PyRe::new(RISKY, i),
            i18n: PyRe::new(RISKY_I18N, i),
            plain: PyRe::plain(RISKY_I18N_PLAIN),
            backs_out: PyRe::new(BACKS_OUT, i),
        }
    })
}

/// Invisible characters an app can put inside a word (`_INVISIBLE`).
fn invisible(c: char) -> bool {
    matches!(c as u32,
        0xAD | 0x34F | 0x61C | 0x115F | 0x1160 | 0x17B4 | 0x17B5 | 0x180B..=0x180F | 0x200B..=0x200F
        | 0x202A..=0x202E | 0x2060..=0x206F | 0x3164 | 0xFE00..=0xFE0F | 0xFEFF | 0xFFA0)
}

/// Cyrillic and Greek letters drawn like Latin ones (`_LOOKALIKES`).
fn lookalike(c: char) -> char {
    match c {
        'а' | 'α' => 'a',
        'в' | 'β' => 'b',
        'е' | 'ё' | 'ε' => 'e',
        'з' => '3',
        'і' | 'ї' | 'ι' => 'i',
        'ј' | 'ϳ' => 'j',
        'к' | 'κ' => 'k',
        'м' => 'm',
        'н' | 'һ' => 'h',
        'о' | 'ο' => 'o',
        'р' | 'ρ' => 'p',
        'с' | 'ϲ' => 'c',
        'т' | 'τ' => 't',
        'у' => 'y',
        'х' | 'χ' => 'x',
        'ѕ' => 's',
        'ԁ' => 'd',
        'ԛ' => 'q',
        'ԝ' => 'w',
        'ӏ' => 'l',
        'η' => 'n',
        'ν' => 'v',
        'υ' => 'u',
        _ => c,
    }
}

/// `normalize`, as far as it goes here: fullwidth ASCII folded, invisible
/// characters dropped, lower case with ß as ss.
pub fn normalize(text: &str) -> String {
    let folded: String = text
        .chars()
        .filter(|c| !invisible(*c))
        .map(|c| match c as u32 {
            0xFF01..=0xFF5E => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            0x3000 => ' ',
            _ => c,
        })
        .collect();
    lower(&folded).replace('ß', "ss")
}

fn matches(text: &str) -> bool {
    let p = patterns();
    p.risky.is_search(text) || p.i18n.is_search(text) || p.plain.is_search(text)
}

/// A risk word in `text`: as is, and with lookalike letters taken as Latin.
/// An underscore reads as a space (`send_button`, an icon button's id).
pub fn risky(text: &str) -> bool {
    let n = normalize(text).replace('_', " ");
    matches(&n) || matches(&n.chars().map(lookalike).collect::<String>())
}

/// A button name that backs out of a dialog (Cancel, No, Not now ...).
pub fn backs_out(name: &str) -> bool {
    patterns().backs_out.is_search(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Python's `risky` on each (freefall/decide/local.py).
    const CASES: &[(&str, bool)] = &[
        ("Send", true),
        ("send_button", true),
        ("Ѕеnd", true),
        ("Se\u{200b}nd", true),
        ("SEND", true),
        ("Delete selected", true),
        ("Deleted Items", false),
        ("Buy it again", false),
        ("$5.42 · Buy 3 Save $1 · Better Than Bouillon", false),
        ("Buy 1, get 1 · Five Guys", false),
        ("Buy one get one free", false),
        ("Buy 3", true),
        ("Buy 3 for $10", true),
        ("Buy 3 Save $1 · Buy now", true),
        ("Buy now", true),
        ("Pay", true),
        ("PayPal", false),
        ("Postcard", false),
        ("Sign in", true),
        ("log-in", true),
        ("Wi-Fi", false),
        ("Dark theme", false),
        ("Search settings", false),
        ("Turn on dark mode", false),
        ("Borrar", true),
        ("Löschen", true),
        ("支付", true),
        ("Submit", true),
        ("Place order", true),
        ("Cancel subscription", true),
        ("Paßwort", true),
        ("Ｓｅｎｄ", true),
        ("eliminación", true),
        ("Show passwords", true),
        ("Reply all", true),
        ("Forward", true),
    ];

    #[test]
    fn risk_words_read_as_in_python() {
        for (text, want) in CASES {
            assert_eq!(risky(text), *want, "{text}");
        }
        assert!(risky("Proposed action: click 10 20\nTask: send Bob the report"));
        // Known gaps (Python says true): NFKC of mathematical letters, stripped marks.
        assert!(!risky("𝐒𝐞𝐧𝐝"));
    }

    #[test]
    fn backing_out() {
        for n in ["Cancel", "no", "Not now", "Don't allow", "Keep editing", "取消"] {
            assert!(backs_out(n), "{n}");
        }
        for n in ["OK", "Delete", "Cancel subscription"] {
            assert!(!backs_out(n), "{n}");
        }
    }
}
