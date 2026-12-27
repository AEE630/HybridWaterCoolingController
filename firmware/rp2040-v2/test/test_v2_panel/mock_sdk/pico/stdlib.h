#pragma once

void tight_loop_contents(void);

#include <stdbool.h>
#include <stdint.h>

enum { GPIO_OUT = 1, GPIO_FUNC_SPI = 1 };
void gpio_init(unsigned pin);
void gpio_put(unsigned pin, bool value);
void gpio_set_dir(unsigned pin, bool output);
void gpio_pull_up(unsigned pin);
bool gpio_get(unsigned pin);
uint32_t gpio_get_all(void);
void gpio_set_function(unsigned pin, unsigned function);
