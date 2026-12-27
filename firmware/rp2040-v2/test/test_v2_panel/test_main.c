#include <unity.h>

void run_display_tests(void);
void run_encoder_tests(void);

void setUp(void) {}
void tearDown(void) {}

int main(void)
{
    UNITY_BEGIN();
    run_display_tests();
    run_encoder_tests();
    return UNITY_END();
}
