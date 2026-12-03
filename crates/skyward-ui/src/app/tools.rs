//! Small offline tools that are useful while the phone is in recovery.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalcOp { Add, Subtract, Multiply, Divide }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalcKey {
    Digit(u8), Decimal, Add, Subtract, Multiply, Divide, Equals, Clear, Backspace, Percent, Sign,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Calculator {
    display: String,
    accumulator: Option<f64>,
    operator: Option<CalcOp>,
    waiting: bool,
    error: bool,
}

impl Default for Calculator {
    fn default() -> Self { Self { display: "0".into(), accumulator: None, operator: None, waiting: false, error: false } }
}

impl Calculator {
    pub fn display(&self) -> &str { &self.display }

    pub fn press(&mut self, key: CalcKey) {
        if self.error && key != CalcKey::Clear { *self = Self::default(); }
        match key {
            CalcKey::Digit(d) if d < 10 => {
                if self.waiting || self.display == "0" { self.display.clear(); self.waiting = false; }
                if self.display.len() < 18 { self.display.push(char::from(b'0' + d)); }
            }
            CalcKey::Decimal => {
                if self.waiting { self.display = "0".into(); self.waiting = false; }
                if !self.display.contains('.') { self.display.push('.'); }
            }
            CalcKey::Clear => *self = Self::default(),
            CalcKey::Backspace => {
                if !self.waiting {
                    self.display.pop();
                    if self.display.is_empty() || self.display == "-" { self.display = "0".into(); }
                }
            }
            CalcKey::Sign => {
                if self.display != "0" {
                    if self.display.starts_with('-') { self.display.remove(0); } else { self.display.insert(0, '-'); }
                }
            }
            CalcKey::Percent => {
                if let Ok(value) = self.display.parse::<f64>() { self.display = format_value(value / 100.0); }
            }
            CalcKey::Add | CalcKey::Subtract | CalcKey::Multiply | CalcKey::Divide => {
                let op = match key { CalcKey::Add => CalcOp::Add, CalcKey::Subtract => CalcOp::Subtract, CalcKey::Multiply => CalcOp::Multiply, CalcKey::Divide => CalcOp::Divide, _ => unreachable!() };
                let value = self.display.parse::<f64>().unwrap_or(0.0);
                if let (Some(left), Some(previous)) = (self.accumulator, self.operator) {
                    if let Some(result) = calculate(left, value, previous) { self.display = format_value(result); self.accumulator = Some(result); }
                    else { self.display = "错误".into(); self.error = true; return; }
                } else { self.accumulator = Some(value); }
                self.operator = Some(op);
                self.waiting = true;
            }
            CalcKey::Equals => {
                if let (Some(left), Some(op)) = (self.accumulator.take(), self.operator.take()) {
                    let right = self.display.parse::<f64>().unwrap_or(0.0);
                    if let Some(result) = calculate(left, right, op) { self.display = format_value(result); self.waiting = true; }
                    else { self.display = "错误".into(); self.error = true; }
                }
            }
            CalcKey::Digit(_) => {}
        }
    }
}

fn calculate(left: f64, right: f64, op: CalcOp) -> Option<f64> {
    match op { CalcOp::Add => Some(left + right), CalcOp::Subtract => Some(left - right), CalcOp::Multiply => Some(left * right), CalcOp::Divide if right != 0.0 => Some(left / right), CalcOp::Divide => None }
}

fn format_value(value: f64) -> String {
    if !value.is_finite() { return "错误".into(); }
    let mut text = format!("{value:.10}");
    while text.contains('.') && text.ends_with('0') { text.pop(); }
    if text.ends_with('.') { text.pop(); }
    if text == "-0" { "0".into() } else { text }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn calculates_and_chains_four_operations() {
        let mut calc = Calculator::default();
        for key in [CalcKey::Digit(1), CalcKey::Digit(2), CalcKey::Add, CalcKey::Digit(3), CalcKey::Multiply, CalcKey::Digit(4), CalcKey::Equals] { calc.press(key); }
        assert_eq!(calc.display(), "60");
    }
    #[test]
    fn handles_decimal_clear_backspace_and_divide_by_zero() {
        let mut calc = Calculator::default();
        for key in [CalcKey::Digit(8), CalcKey::Decimal, CalcKey::Digit(5), CalcKey::Backspace] { calc.press(key); }
        assert_eq!(calc.display(), "8.");
        calc.press(CalcKey::Clear);
        for key in [CalcKey::Digit(4), CalcKey::Divide, CalcKey::Digit(0), CalcKey::Equals] { calc.press(key); }
        assert_eq!(calc.display(), "错误");
    }
}
