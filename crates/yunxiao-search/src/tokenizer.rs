use tantivy::tokenizer::{Token, TokenStream, Tokenizer};

#[derive(Clone, Default)]
pub struct MixedTokenizer;

impl Tokenizer for MixedTokenizer {
    type TokenStream<'a> = MixedTokenStream;

    fn token_stream<'a>(&mut self, text: &'a str) -> Self::TokenStream<'a> {
        MixedTokenStream { tokens: tokenize(text), index: 0, token: Token::default() }
    }
}

pub struct MixedTokenStream {
    tokens: Vec<Token>,
    index: usize,
    token: Token,
}

impl TokenStream for MixedTokenStream {
    fn advance(&mut self) -> bool {
        if self.index >= self.tokens.len() {
            return false;
        }
        self.token = self.tokens[self.index].clone();
        self.index += 1;
        true
    }

    fn token(&self) -> &Token {
        &self.token
    }

    fn token_mut(&mut self) -> &mut Token {
        &mut self.token
    }
}

pub fn tokenize(text: &str) -> Vec<Token> {
    let chars = text.char_indices().collect::<Vec<_>>();
    let mut tokens = Vec::new();
    let mut index = 0;
    let mut position = 0;

    while index < chars.len() {
        let (start, character) = chars[index];
        if character.is_ascii_alphanumeric() {
            let mut end = start + character.len_utf8();
            index += 1;
            while index < chars.len() && chars[index].1.is_ascii_alphanumeric() {
                end = chars[index].0 + chars[index].1.len_utf8();
                index += 1;
            }
            push_token(&mut tokens, &mut position, &text[start..end], start, end);
        } else if is_cjk(character) {
            let run_start = index;
            index += 1;
            while index < chars.len() && is_cjk(chars[index].1) {
                index += 1;
            }
            let run = &chars[run_start..index];
            if run.len() == 1 {
                push_token(
                    &mut tokens,
                    &mut position,
                    &text[start..start + character.len_utf8()],
                    start,
                    start + character.len_utf8(),
                );
            } else {
                for pair in run.windows(2) {
                    let from = pair[0].0;
                    let to = pair[1].0 + pair[1].1.len_utf8();
                    push_token(&mut tokens, &mut position, &text[from..to], from, to);
                }
            }
        } else {
            index += 1;
        }
    }
    tokens
}

fn push_token(tokens: &mut Vec<Token>, position: &mut usize, text: &str, from: usize, to: usize) {
    tokens.push(Token {
        text: text.to_owned(),
        position: *position,
        offset_from: from,
        offset_to: to,
        ..Token::default()
    });
    *position += 1;
}

fn is_cjk(character: char) -> bool {
    matches!(
        character,
        '\u{3400}'..='\u{4dbf}'
            | '\u{4e00}'..='\u{9fff}'
            | '\u{f900}'..='\u{faff}'
            | '\u{20000}'..='\u{2fa1f}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizes_cjk_bigrams_and_ascii_words() {
        let tokens = tokenize("获取workitem工作项");
        let texts = tokens.into_iter().map(|token| token.text).collect::<Vec<_>>();
        assert!(texts.contains(&"workitem".into()));
        assert!(texts.contains(&"工作".into()));
        assert!(texts.contains(&"作项".into()));
    }
}
